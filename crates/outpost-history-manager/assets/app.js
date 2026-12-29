(() => {
  'use strict';

  const csrfToken = document.querySelector('meta[name="hm-token"]')?.getAttribute('content') || '';

  const state = {
    report: null,
    activeTab: 'fs', // 'fs' | 'project' | 'date' | 'db_only'
    projectTree: [],
    dateTree: [],
    expanded: new Set(),
    selected: new Set(), // Set<item.id>
    activeNodeId: null,
    search: '',
    toolFilter: '',
    statusFilter: '',
    dateAfter: '',  // 'YYYY-MM-DD' (inclusive >=)
    dateBefore: '', // 'YYYY-MM-DD' (strictly <)
    sortBy: 'disk_desc',
    // Active server-side content recall or related-conversations filter:
    // { mode: 'content' | 'related', label: string, query?: string, role?: string, hitsByItemId: Map<string, hit> }
    recall: null,
    itemsById: new Map(),
    nodeById: new Map(),
    descendantIds: new Map(), // dir.id -> string[] of leaf item IDs
    previewCache: new Map(),
    busy: false,
  };

  const els = {
    scanMeta: document.getElementById('scanMeta'),
    dbPathInput: document.getElementById('dbPathInput'),
    dbCandidates: document.getElementById('dbCandidates'),
    loadDbBtn: document.getElementById('loadDbBtn'),
    machineControl: document.getElementById('machineControl'),
    machineSelect: document.getElementById('machineSelect'),
    gcBtn: document.getElementById('gcBtn'),
    rescanBtn: document.getElementById('rescanBtn'),
    warningBanner: document.getElementById('warningBanner'),
    toastBanner: document.getElementById('toastBanner'),
    kpiDiskBytes: document.getElementById('kpiDiskBytes'),
    kpiDiskSub: document.getElementById('kpiDiskSub'),
    toolChips: document.getElementById('toolChips'),
    kpiDbBytes: document.getElementById('kpiDbBytes'),
    kpiDbSub: document.getElementById('kpiDbSub'),
    kpiDbModel: document.getElementById('kpiDbModel'),
    kpiCoveragePct: document.getElementById('kpiCoveragePct'),
    kpiCoverageBar: document.getElementById('kpiCoverageBar'),
    kpiCoverageSub: document.getElementById('kpiCoverageSub'),
    kpiOrphans: document.getElementById('kpiOrphans'),
    kpiOrphansSub: document.getElementById('kpiOrphansSub'),
    selectOrphansBtn: document.getElementById('selectOrphansBtn'),
    tabFs: document.getElementById('tabFs'),
    tabProject: document.getElementById('tabProject'),
    tabDate: document.getElementById('tabDate'),
    tabDbOnly: document.getElementById('tabDbOnly'),
    tabFsCount: document.getElementById('tabFsCount'),
    tabProjectCount: document.getElementById('tabProjectCount'),
    tabDateCount: document.getElementById('tabDateCount'),
    tabDbOnlyCount: document.getElementById('tabDbOnlyCount'),
    expandAllBtn: document.getElementById('expandAllBtn'),
    collapseAllBtn: document.getElementById('collapseAllBtn'),
    searchInput: document.getElementById('searchInput'),
    searchRoleSelect: document.getElementById('searchRoleSelect'),
    searchWholeWordCheck: document.getElementById('searchWholeWordCheck'),
    searchLineageCheck: document.getElementById('searchLineageCheck'),
    contentSearchBtn: document.getElementById('contentSearchBtn'),
    recallBanner: document.getElementById('recallBanner'),
    recallBannerText: document.getElementById('recallBannerText'),
    selectRecalledBtn: document.getElementById('selectRecalledBtn'),
    clearRecallBtn: document.getElementById('clearRecallBtn'),
    toolFilter: document.getElementById('toolFilter'),
    statusFilter: document.getElementById('statusFilter'),
    dateAfterInput: document.getElementById('dateAfterInput'),
    dateBeforeInput: document.getElementById('dateBeforeInput'),
    clearDateBtn: document.getElementById('clearDateBtn'),
    sortSelect: document.getElementById('sortSelect'),
    treeContainer: document.getElementById('treeContainer'),
    selectionBar: document.getElementById('selectionBar'),
    selectionSummary: document.getElementById('selectionSummary'),
    clearSelectionBtn: document.getElementById('clearSelectionBtn'),
    reviewDeleteBtn: document.getElementById('reviewDeleteBtn'),
    inspectorEmpty: document.getElementById('inspectorEmpty'),
    inspectorBody: document.getElementById('inspectorBody'),
    deleteModal: document.getElementById('deleteModal'),
    closeModalBtn: document.getElementById('closeModalBtn'),
    cancelDeleteBtn: document.getElementById('cancelDeleteBtn'),
    confirmDeleteBtn: document.getElementById('confirmDeleteBtn'),
    optDeleteFs: document.getElementById('optDeleteFs'),
    optDeleteDb: document.getElementById('optDeleteDb'),
    optVacuum: document.getElementById('optVacuum'),
    deletePreviewBox: document.getElementById('deletePreviewBox'),
  };

  function fmtBytes(n) {
    if (!n || n <= 0) return '0 B';
    const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
    let v = n;
    let i = 0;
    while (v >= 1024 && i + 1 < units.length) {
      v /= 1024;
      i += 1;
    }
    return i === 0 ? `${Math.round(v)} B` : `${v.toFixed(v >= 100 ? 0 : 1)} ${units[i]}`;
  }

  function fmtNum(n) {
    return (n || 0).toLocaleString();
  }

  function fmtRelTime(iso) {
    if (!iso) return '—';
    const ms = Date.parse(iso);
    if (Number.isNaN(ms)) return iso.slice(0, 10);
    const diffSec = Math.floor((Date.now() - ms) / 1000);
    if (diffSec < 60) return 'just now';
    const min = Math.floor(diffSec / 60);
    if (min < 60) return `${min}m ago`;
    const hr = Math.floor(min / 60);
    if (hr < 24) return `${hr}h ago`;
    const day = Math.floor(hr / 24);
    if (day < 60) return `${day}d ago`;
    return iso.slice(0, 10);
  }

  function esc(str) {
    return String(str ?? '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;');
  }

  function statusPill(status, db) {
    switch (status) {
      case 'indexed':
        return '<span class="pill pill-indexed">Indexed</span>';
      case 'partial': {
        const extra = db ? ` ${db.embeddedChunks}/${db.searchableChunks}` : '';
        return `<span class="pill pill-partial">Partial${esc(extra)}</span>`;
      }
      case 'text_only':
        return '<span class="pill pill-text">Text only</span>';
      case 'stale':
        return '<span class="pill pill-stale">Stale</span>';
      case 'not_indexed':
        return '<span class="pill pill-none">Not indexed</span>';
      case 'db_orphan':
        return '<span class="pill pill-orphan">DB orphan</span>';
      case 'remote_machine':
        return '<span class="pill pill-remote">Remote</span>';
      default:
        return '<span class="pill pill-none">No DB</span>';
    }
  }

  function dirStatusPill(stats, dbAvailable) {
    if (!dbAvailable) return '<span class="pill pill-none">No DB</span>';
    const n = stats.itemCount;
    if (n === 0) return '<span class="pill pill-none">Empty</span>';
    if (stats.dbOrphanCount === n) return `<span class="pill pill-orphan">${n} DB orphan</span>`;
    if (stats.remoteCount === n) return `<span class="pill pill-remote">${n} remote</span>`;
    if (stats.indexedCount === n) return `<span class="pill pill-indexed">All indexed (${n})</span>`;
    const inDb = stats.indexedCount + stats.partialCount + stats.textOnlyCount + stats.staleCount;
    if (inDb === 0) return `<span class="pill pill-none">0/${n} indexed</span>`;
    const notes = [];
    if (stats.partialCount > 0) notes.push(`${stats.partialCount} partial`);
    if (stats.textOnlyCount > 0) notes.push(`${stats.textOnlyCount} text-only`);
    if (stats.staleCount > 0) notes.push(`${stats.staleCount} stale`);
    if (inDb === n) {
      const cls = (stats.partialCount === 0 && stats.textOnlyCount === 0) ? 'pill-stale' : 'pill-partial';
      return `<span class="pill ${cls}">${inDb}/${n} in DB (${notes.join(', ')})</span>`;
    }
    return `<span class="pill pill-partial">${inDb}/${n} in DB${notes.length ? ` (${notes.join(', ')})` : ''}</span>`;
  }

  async function apiGet(url) {
    const res = await fetch(url, { cache: 'no-store' });
    const data = await res.json();
    if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
    return data;
  }

  async function apiPost(url, body) {
    const res = await fetch(url, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'X-History-Manager-Token': csrfToken,
      },
      body: JSON.stringify(body ?? {}),
      cache: 'no-store',
    });
    const data = await res.json();
    if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
    return data;
  }

  function showToast(msg, isError = false) {
    els.toastBanner.textContent = msg;
    els.toastBanner.className = isError ? 'banner banner-warn' : 'banner banner-ok';
    els.toastBanner.hidden = false;
    clearTimeout(showToast._timer);
    showToast._timer = setTimeout(() => {
      els.toastBanner.hidden = true;
    }, 9000);
  }

  function makeLeafNode(item, idPrefix = '') {
    const stats = {
      itemCount: 1,
      diskBytes: item.diskBytes || 0,
      fallbackBytes: item.fallbackBytes || 0,
      totalDiskBytes: item.totalDiskBytes || 0,
      indexedCount: item.indexStatus === 'indexed' ? 1 : 0,
      partialCount: item.indexStatus === 'partial' ? 1 : 0,
      textOnlyCount: item.indexStatus === 'text_only' ? 1 : 0,
      staleCount: item.indexStatus === 'stale' ? 1 : 0,
      notIndexedCount: (item.indexStatus === 'not_indexed' || item.indexStatus === 'no_database') ? 1 : 0,
      dbOrphanCount: item.indexStatus === 'db_orphan' ? 1 : 0,
      remoteCount: item.indexStatus === 'remote_machine' ? 1 : 0,
      dbMessages: item.db?.messageCount || 0,
      dbChunks: item.db?.totalChunks || 0,
      dbSearchableChunks: item.db?.searchableChunks || 0,
      dbEmbeddedChunks: item.db?.embeddedChunks || 0,
      dbPendingChunks: item.db?.pendingChunks || 0,
      dbVectors: item.db?.embeddingVectors || 0,
      dbEstimatedBytes: item.db?.estimatedDbBytes || 0,
      latestModifiedAt: item.modifiedAt || item.db?.lastAt || null,
    };
    const fileName = item.path.split(/[\\/]/).pop() || item.path;
    return {
      id: idPrefix ? `${idPrefix}${item.id}` : item.id,
      name: fileName,
      path: item.path,
      kind: 'file',
      tool: item.tool,
      toolLabel: item.toolLabel,
      stats,
      item,
      children: [],
    };
  }

  function rollupDirNode(id, name, path, children) {
    const stats = {
      itemCount: 0, diskBytes: 0, fallbackBytes: 0, totalDiskBytes: 0,
      indexedCount: 0, partialCount: 0, textOnlyCount: 0, staleCount: 0,
      notIndexedCount: 0, dbOrphanCount: 0, remoteCount: 0,
      dbMessages: 0, dbChunks: 0, dbSearchableChunks: 0, dbEmbeddedChunks: 0,
      dbPendingChunks: 0, dbVectors: 0, dbEstimatedBytes: 0, latestModifiedAt: null,
    };
    let tool = null;
    let mixedTool = false;
    for (const ch of children) {
      const s = ch.stats;
      stats.itemCount += s.itemCount;
      stats.diskBytes += s.diskBytes;
      stats.fallbackBytes += s.fallbackBytes;
      stats.totalDiskBytes += s.totalDiskBytes;
      stats.indexedCount += s.indexedCount;
      stats.partialCount += s.partialCount;
      stats.textOnlyCount += s.textOnlyCount;
      stats.staleCount += s.staleCount;
      stats.notIndexedCount += s.notIndexedCount;
      stats.dbOrphanCount += s.dbOrphanCount;
      stats.remoteCount += s.remoteCount;
      stats.dbMessages += s.dbMessages;
      stats.dbChunks += s.dbChunks;
      stats.dbSearchableChunks += s.dbSearchableChunks;
      stats.dbEmbeddedChunks += s.dbEmbeddedChunks;
      stats.dbPendingChunks += s.dbPendingChunks;
      stats.dbVectors += s.dbVectors;
      stats.dbEstimatedBytes += s.dbEstimatedBytes;
      if (s.latestModifiedAt && (!stats.latestModifiedAt || s.latestModifiedAt > stats.latestModifiedAt)) {
        stats.latestModifiedAt = s.latestModifiedAt;
      }
      if (!mixedTool) {
        if (!tool) tool = ch.tool || null;
        else if (ch.tool !== tool) { tool = null; mixedTool = true; }
      }
    }
    return { id, name, path, kind: 'directory', tool, toolLabel: tool, stats, item: null, children };
  }

  /**
   * Build a deterministic Working Directory (cwd) -> Outpost Session / Fork Lineage tree
   * across all items (both on-disk and DB orphans).
   */
  function buildProjectLineageTree() {
    const allItems = Array.from(state.itemsById.values());
    const bySourceKey = new Map();
    for (const it of allItems) {
      if (it.db?.sourceKey) bySourceKey.set(it.db.sourceKey, it);
    }

    // Union-Find over items sharing an Outpost session, fork parent_id, or native session ID.
    const parent = new Map();
    const find = (x) => {
      let r = x;
      while (parent.get(r) !== r) r = parent.get(r);
      let c = x;
      while (parent.get(c) !== r) { const n = parent.get(c); parent.set(c, r); c = n; }
      return r;
    };
    const union = (a, b) => {
      const ra = find(a), rb = find(b);
      if (ra !== rb) parent.set(ra, rb);
    };
    for (const it of allItems) parent.set(it.id, it.id);

    const byOutpost = new Map();
    const byNative = new Map();
    for (const it of allItems) {
      const os = it.managedSessionId || it.db?.outpostSession;
      if (os) {
        if (byOutpost.has(os)) union(it.id, byOutpost.get(os));
        else byOutpost.set(os, it.id);
      }
      if (it.db?.parentId && bySourceKey.has(it.db.parentId)) {
        union(it.id, bySourceKey.get(it.db.parentId).id);
      }
      const nid = it.nativeId || it.db?.nativeId;
      if (nid) {
        const nkey = `${it.machineId || ''}\0${it.tool}\0${nid}`;
        if (byNative.has(nkey)) union(it.id, byNative.get(nkey));
        else byNative.set(nkey, it.id);
      }
    }

    // Group connected lineage components, then place each component under its primary cwd.
    const comps = new Map();
    for (const it of allItems) {
      const r = find(it.id);
      if (!comps.has(r)) comps.set(r, []);
      comps.get(r).push(it);
    }

    const byCwd = new Map();
    for (const [compKey, members] of comps.entries()) {
      // Pick the most specific non-empty cwd in the lineage group.
      let bestCwd = '';
      for (const m of members) {
        const c = (m.cwd || m.db?.cwd || '').trim();
        if (c.length > bestCwd.length) bestCwd = c;
      }
      const cwdKey = bestCwd || '(no working directory)';
      if (!byCwd.has(cwdKey)) byCwd.set(cwdKey, []);
      byCwd.get(cwdKey).push({ compKey, members });
    }

    const roots = [];
    for (const [cwd, groups] of byCwd.entries()) {
      const children = [];
      for (const { compKey, members } of groups) {
        if (members.length === 1) {
          children.push(makeLeafNode(members[0], 'projleaf:'));
        } else {
          const osName = members.find(m => m.managedSessionName)?.managedSessionName;
          const osId = members.find(m => m.managedSessionId || m.db?.outpostSession);
          const osStr = osId ? (osId.managedSessionId || osId.db?.outpostSession) : null;
          const title = osName
            ? `Outpost Session: ${osName}`
            : (osStr ? `Outpost Session: ${osStr.slice(0, 12)}…` : `Fork Lineage (${members.length} conversations)`);
          const leaves = members.map(m => makeLeafNode(m, 'projleaf:'));
          children.push(rollupDirNode(`projgrp:${compKey}`, title, `${cwd} :: ${title}`, leaves));
        }
      }
      roots.push(rollupDirNode(`projcwd:${cwd}`, cwd, cwd, children));
    }
    return roots;
  }

  /**
   * Build a chronological Year-Month (YYYY-MM) -> Day (YYYY-MM-DD) tree across all items
   * (using local calendar dates from each item's latest activity timestamp).
   */
  function buildDateTree() {
    const allItems = Array.from(state.itemsById.values());
    const months = new Map(); // 'YYYY-MM' -> Map<'YYYY-MM-DD', item[]>

    for (const it of allItems) {
      const iso = it.modifiedAt || it.db?.lastAt || it.db?.firstAt || '';
      const ms = iso ? Date.parse(iso) : NaN;
      let monthKey = '(unknown date)';
      let dayKey = '(unknown date)';
      if (!Number.isNaN(ms)) {
        const d = new Date(ms);
        const yyyy = String(d.getFullYear());
        const mm = String(d.getMonth() + 1).padStart(2, '0');
        const dd = String(d.getDate()).padStart(2, '0');
        monthKey = `${yyyy}-${mm}`;
        dayKey = `${yyyy}-${mm}-${dd}`;
      }
      if (!months.has(monthKey)) months.set(monthKey, new Map());
      const days = months.get(monthKey);
      if (!days.has(dayKey)) days.set(dayKey, []);
      days.get(dayKey).push(it);
    }

    const roots = [];
    for (const [monthKey, days] of months.entries()) {
      const dayNodes = [];
      for (const [dayKey, items] of days.entries()) {
        const leaves = items.map(it => makeLeafNode(it, 'dateleaf:'));
        dayNodes.push(rollupDirNode(`dateday:${dayKey}`, dayKey, dayKey, leaves));
      }
      roots.push(rollupDirNode(`datemonth:${monthKey}`, monthKey, monthKey, dayNodes));
    }
    return roots;
  }

  function parseLocalDayStartMs(yyyyMmDd) {
    if (!yyyyMmDd) return null;
    const parts = yyyyMmDd.split('-').map(Number);
    if (parts.length !== 3 || parts.some(Number.isNaN)) return null;
    return new Date(parts[0], parts[1] - 1, parts[2], 0, 0, 0, 0).getTime();
  }

  function fmtLocalDateInput(date) {
    const yyyy = String(date.getFullYear());
    const mm = String(date.getMonth() + 1).padStart(2, '0');
    const dd = String(date.getDate()).padStart(2, '0');
    return `${yyyy}-${mm}-${dd}`;
  }

  function indexTrees(report) {
    state.itemsById.clear();
    state.nodeById.clear();
    state.descendantIds.clear();

    function walk(node) {
      state.nodeById.set(node.id, node);
      if (node.kind === 'file' && node.item) {
        state.itemsById.set(node.item.id, node.item);
        return [node.item.id];
      }
      const ids = [];
      for (const ch of node.children || []) {
        const sub = walk(ch);
        for (const id of sub) ids.push(id);
      }
      state.descendantIds.set(node.id, ids);
      return ids;
    }

    for (const root of report.filesystemTree || []) walk(root);
    for (const root of report.dbOnlyTree || []) walk(root);

    state.projectTree = buildProjectLineageTree();
    for (const root of state.projectTree) walk(root);

    state.dateTree = buildDateTree();
    for (const root of state.dateTree) walk(root);

    // Prune any previously selected IDs that no longer exist.
    for (const id of Array.from(state.selected)) {
      if (!state.itemsById.has(id)) state.selected.delete(id);
    }
    if (state.activeNodeId && !state.nodeById.has(state.activeNodeId)) {
      state.activeNodeId = null;
    }
  }

  function applyReport(report, autoExpandRoots = false) {
    state.report = report;
    state.previewCache.clear();
    indexTrees(report);

    if (autoExpandRoots) {
      state.expanded.clear();
      for (const root of report.filesystemTree || []) {
        state.expanded.add(root.id);
      }
      for (const root of report.dbOnlyTree || []) {
        state.expanded.add(root.id);
      }
    }

    renderHeaderAndKpis();
    renderTree();
    renderSelectionBar();
    renderInspector();
  }

  function renderHeaderAndKpis() {
    const r = state.report;
    if (!r) return;
    const db = r.database;

    els.scanMeta.textContent = `Scanned in ${r.scanDurationMs} ms · ${r.roots.filter(x => x.exists).length} active store roots · state ${r.stateDir}`;

    els.dbPathInput.value = db.path || '';
    els.dbCandidates.innerHTML = (db.discoveredCandidates || [])
      .map(p => `<option value="${esc(p)}"></option>`)
      .join('');

    // Machine dropdown (only when DB has machines)
    if (db.available && db.machines && db.machines.length > 0) {
      els.machineControl.hidden = false;
      const opts = ['<option value="__all__">All machines</option>'];
      for (const m of db.machines) {
        const label = `${m.name} (${m.host || m.id})${m.isLocal ? ' ★ local' : ''} — ${m.sources} src`;
        opts.push(`<option value="${esc(m.id)}">${esc(label)}</option>`);
      }
      els.machineSelect.innerHTML = opts.join('');
      els.machineSelect.value = db.selectedMachineId || '__all__';
    } else {
      els.machineControl.hidden = true;
    }

    // GC & Vacuum button
    els.gcBtn.disabled = !db.available || state.busy;
    const gcHint = db.available && (db.orphanDocuments > 0 || db.orphanChunks > 0 || db.freelistBytes > 1024 * 1024)
      ? ` (${fmtNum(db.orphanDocuments + db.orphanChunks)} orph · ${fmtBytes(db.freelistBytes)})`
      : '';
    els.gcBtn.textContent = `GC & Vacuum${gcHint}`;

    // Warnings
    if (r.warnings && r.warnings.length > 0) {
      els.warningBanner.innerHTML = `<span>${r.warnings.map(esc).join(' · ')}</span>`;
      els.warningBanner.hidden = false;
    } else {
      els.warningBanner.hidden = true;
    }

    // Disk KPI
    const diskCount = (r.summary.itemCount || 0) - (r.summary.dbOrphanCount || 0) - (r.summary.remoteCount || 0);
    els.kpiDiskBytes.textContent = fmtBytes(r.summary.totalDiskBytes);
    els.kpiDiskSub.textContent = `${fmtNum(diskCount)} transcripts (${fmtBytes(r.summary.diskBytes)} primary${r.summary.fallbackBytes > 0 ? ` + ${fmtBytes(r.summary.fallbackBytes)} fallback` : ''})`;

    const tools = Object.entries(r.byTool || {}).sort((a, b) => b[1].totalDiskBytes - a[1].totalDiskBytes);
    els.toolChips.innerHTML = tools
      .map(([tool, st]) => `<span class="tool-chip" data-tool="${esc(tool)}">${esc(tool)} ${fmtBytes(st.totalDiskBytes)}</span>`)
      .join('');

    // Populate tool filter dropdown preserving selection
    const curTool = els.toolFilter.value;
    els.toolFilter.innerHTML = '<option value="">All harnesses</option>' +
      tools.map(([tool, st]) => `<option value="${esc(tool)}">${esc(tool)} (${st.itemCount})</option>`).join('');
    els.toolFilter.value = curTool;

    // DB KPI
    if (db.available) {
      els.kpiDbBytes.textContent = fmtBytes(db.totalFileBytes);
      els.kpiDbSub.textContent = `${fmtNum(db.totalSources)} sources · ${fmtNum(db.totalMessages)} msgs · ${fmtNum(db.totalEmbeddings)} vecs`;
      els.kpiDbModel.textContent = `v${db.schemaVersion || '?'} · ${db.embeddingModel || 'unknown model'} · freelist ${fmtBytes(db.freelistBytes)}`;
    } else {
      els.kpiDbBytes.textContent = 'Not loaded';
      els.kpiDbSub.textContent = db.error || 'No history.sqlite found in data dir';
      els.kpiDbModel.textContent = 'Enter a path above or pass --history-db';
    }

    // Coverage KPI
    if (db.available) {
      const pct = db.searchableChunks > 0
        ? Math.round((db.embeddedChunks / db.searchableChunks) * 1000) / 10
        : (r.summary.indexedCount > 0 ? 100 : 0);
      els.kpiCoveragePct.textContent = `${pct.toFixed(1)}%`;
      els.kpiCoverageBar.style.width = `${Math.min(100, pct)}%`;
      els.kpiCoverageSub.textContent = `${fmtNum(db.embeddedChunks)}/${fmtNum(db.searchableChunks)} chunks embedded · ${fmtNum(r.summary.notIndexedCount)} disk files not indexed`;
    } else {
      els.kpiCoveragePct.textContent = '—';
      els.kpiCoverageBar.style.width = '0%';
      els.kpiCoverageSub.textContent = 'Load history.sqlite to view semantic coverage';
    }

    // Orphans KPI
    if (db.available) {
      const dbOrphanSources = r.summary.dbOrphanCount || 0;
      els.kpiOrphans.textContent = `${fmtNum(dbOrphanSources)} sources`;
      els.kpiOrphansSub.textContent = `${fmtNum(db.orphanDocuments)} orphan docs · ${fmtNum(db.orphanChunks)} orphan chunks · ${fmtBytes(db.freelistBytes)} freelist`;
      els.selectOrphansBtn.hidden = dbOrphanSources === 0;
    } else {
      els.kpiOrphans.textContent = '—';
      els.kpiOrphansSub.textContent = 'Unavailable without history.sqlite';
      els.selectOrphansBtn.hidden = true;
    }

    // Tabs
    els.tabFsCount.textContent = fmtNum(diskCount);
    els.tabProjectCount.textContent = fmtNum(state.projectTree.length);
    els.tabDateCount.textContent = fmtNum(state.dateTree.length);
    els.tabDbOnlyCount.textContent = fmtNum((r.summary.dbOrphanCount || 0) + (r.summary.remoteCount || 0));
  }

  function itemMatchesFilters(item) {
    if (state.toolFilter && item.tool !== state.toolFilter) return false;
    if (state.statusFilter && item.indexStatus !== state.statusFilter) return false;
    if (state.dateAfter || state.dateBefore) {
      const iso = item.modifiedAt || item.db?.lastAt || item.db?.firstAt || '';
      const ms = iso ? Date.parse(iso) : NaN;
      if (Number.isNaN(ms)) return false;
      const afterMs = parseLocalDayStartMs(state.dateAfter);
      const beforeMs = parseLocalDayStartMs(state.dateBefore);
      if (afterMs !== null && ms < afterMs) return false;
      if (beforeMs !== null && ms >= beforeMs) return false;
    }
    if (state.recall) {
      return state.recall.hitsByItemId.has(item.id);
    }
    if (state.search) {
      const q = state.search.toLowerCase();
      const hay = `${item.path}\n${item.cwd || ''}\n${item.title || ''}\n${item.nativeId || ''}\n${item.managedSessionName || ''}`.toLowerCase();
      if (!hay.includes(q)) return false;
    }
    return true;
  }

  function subtreeHitCount(node) {
    if (!state.recall) return 0;
    if (node.kind === 'file' && node.item) {
      const h = state.recall.hitsByItemId.get(node.item.id);
      return h ? (h.hitCount || 1) : 0;
    }
    let sum = 0;
    for (const ch of node.children || []) sum += subtreeHitCount(ch);
    return sum;
  }

  function filterAndSortNodes(nodes) {
    const out = [];
    for (const node of nodes || []) {
      if (node.kind === 'file') {
        if (node.item && itemMatchesFilters(node.item)) {
          out.push(node);
        }
      } else {
        const filteredChildren = filterAndSortNodes(node.children);
        if (filteredChildren.length > 0) {
          // Recompute visible stats for accurate filtered counts/sizes
          const stats = {
            itemCount: 0, diskBytes: 0, fallbackBytes: 0, totalDiskBytes: 0,
            indexedCount: 0, partialCount: 0, textOnlyCount: 0, staleCount: 0,
            notIndexedCount: 0, dbOrphanCount: 0, remoteCount: 0,
            dbMessages: 0, dbChunks: 0, dbSearchableChunks: 0, dbEmbeddedChunks: 0,
            dbPendingChunks: 0, dbVectors: 0, dbEstimatedBytes: 0, latestModifiedAt: null,
          };
          for (const ch of filteredChildren) {
            const s = ch.stats;
            stats.itemCount += s.itemCount;
            stats.diskBytes += s.diskBytes;
            stats.fallbackBytes += s.fallbackBytes;
            stats.totalDiskBytes += s.totalDiskBytes;
            stats.indexedCount += s.indexedCount;
            stats.partialCount += s.partialCount;
            stats.textOnlyCount += s.textOnlyCount;
            stats.staleCount += s.staleCount;
            stats.notIndexedCount += s.notIndexedCount;
            stats.dbOrphanCount += s.dbOrphanCount;
            stats.remoteCount += s.remoteCount;
            stats.dbMessages += s.dbMessages;
            stats.dbChunks += s.dbChunks;
            stats.dbSearchableChunks += s.dbSearchableChunks;
            stats.dbEmbeddedChunks += s.dbEmbeddedChunks;
            stats.dbPendingChunks += s.dbPendingChunks;
            stats.dbVectors += s.dbVectors;
            stats.dbEstimatedBytes += s.dbEstimatedBytes;
            if (s.latestModifiedAt && (!stats.latestModifiedAt || s.latestModifiedAt > stats.latestModifiedAt)) {
              stats.latestModifiedAt = s.latestModifiedAt;
            }
          }
          out.push({ ...node, stats, children: filteredChildren });
        }
      }
    }

    out.sort((a, b) => {
      switch (state.sortBy) {
        case 'hits_desc':
          return (subtreeHitCount(b) - subtreeHitCount(a))
            || (b.stats.totalDiskBytes - a.stats.totalDiskBytes)
            || a.name.localeCompare(b.name);
        case 'db_desc':
          return (b.stats.dbEstimatedBytes - a.stats.dbEstimatedBytes)
            || (b.stats.dbMessages - a.stats.dbMessages)
            || a.name.localeCompare(b.name);
        case 'mod_desc':
          return (b.stats.latestModifiedAt || '').localeCompare(a.stats.latestModifiedAt || '');
        case 'mod_asc':
          return (a.stats.latestModifiedAt || '9999').localeCompare(b.stats.latestModifiedAt || '9999');
        case 'name_asc':
          return a.name.localeCompare(b.name);
        case 'disk_desc':
        default:
          return (b.stats.totalDiskBytes - a.stats.totalDiskBytes)
            || (b.stats.dbEstimatedBytes - a.stats.dbEstimatedBytes)
            || a.name.localeCompare(b.name);
      }
    });

    return out;
  }

  function collectLeafIdsFromNodes(nodes, into = []) {
    for (const n of nodes) {
      if (n.kind === 'file' && n.item) into.push(n.item.id);
      else collectLeafIdsFromNodes(n.children || [], into);
    }
    return into;
  }

  function getActiveRawTree() {
    if (!state.report) return [];
    if (state.activeTab === 'project') return state.projectTree || [];
    if (state.activeTab === 'date') return state.dateTree || [];
    return state.activeTab === 'fs'
      ? (state.report.filesystemTree || [])
      : (state.report.dbOnlyTree || []);
  }

  function renderTree() {
    const r = state.report;
    if (!r) return;
    const rawRoots = getActiveRawTree();
    const visibleRoots = filterAndSortNodes(rawRoots);
    const autoExpand = Boolean(state.search || state.recall);

    els.clearDateBtn.hidden = !(state.dateAfter || state.dateBefore);

    if (state.recall) {
      els.recallBannerText.textContent = state.recall.label;
      els.recallBanner.hidden = false;
    } else if (state.dateAfter || state.dateBefore) {
      const visLeafIds = collectLeafIdsFromNodes(visibleRoots);
      let visDisk = 0;
      let visDb = 0;
      for (const id of visLeafIds) {
        const it = state.itemsById.get(id);
        if (!it) continue;
        visDisk += it.totalDiskBytes || 0;
        visDb += it.db?.estimatedDbBytes || 0;
      }
      const rangeParts = [];
      if (state.dateAfter) rangeParts.push(`on/after ${state.dateAfter}`);
      if (state.dateBefore) rangeParts.push(`before ${state.dateBefore}`);
      els.recallBannerText.textContent = `Date filter (${rangeParts.join(' and ')}): ${fmtNum(visLeafIds.length)} conversation${visLeafIds.length === 1 ? '' : 's'} · ${fmtBytes(visDisk)} on disk · ~${fmtBytes(visDb)} in DB`;
      els.recallBanner.hidden = false;
    } else {
      els.recallBanner.hidden = true;
    }

    if (visibleRoots.length === 0) {
      els.treeContainer.innerHTML = `<div class="empty-state">${
        rawRoots.length === 0
          ? (state.activeTab === 'fs' ? 'No native LLM transcripts discovered on disk.' : 'No DB-only or orphaned sources found.')
          : 'No paths match the current filter.'
      }</div>`;
      return;
    }

    const maxBytes = Math.max(1, ...visibleRoots.map(n => Math.max(n.stats.totalDiskBytes, n.stats.dbEstimatedBytes)));
    const rowsHtml = [];
    const dbAvailable = r.database.available;

    function emit(node, ancestorsHasMore, isLast) {
      const depth = ancestorsHasMore.length;
      const isDir = node.kind === 'directory';
      const isExpanded = isDir && (autoExpand || state.expanded.has(node.id));
      const leafIds = isDir ? collectLeafIdsFromNodes([node]) : [node.item.id];
      let selCount = 0;
      for (const id of leafIds) {
        if (state.selected.has(id)) selCount += 1;
      }
      const checked = selCount > 0 && selCount === leafIds.length;
      const indeterminate = selCount > 0 && selCount < leafIds.length;
      const isActive = state.activeNodeId === node.id;

      // Render crisp vertical tree connector guides (VS Code / file-explorer style).
      let guidesHtml = '';
      if (depth > 0) {
        const spans = [];
        for (let i = 0; i < depth - 1; i++) {
          spans.push(`<span class="indent-guide ${ancestorsHasMore[i] ? '' : 'empty'}"></span>`);
        }
        spans.push(`<span class="indent-guide branch ${isLast ? 'branch-last' : ''}"></span>`);
        guidesHtml = `<span class="tree-guides">${spans.join('')}</span>`;
      }

      const barBasis = state.activeTab === 'fs' ? node.stats.totalDiskBytes : node.stats.dbEstimatedBytes;
      const barPct = Math.max(barBasis > 0 ? 2 : 0, Math.min(100, (barBasis / maxBytes) * 100));

      let subtitle = '';
      if (isDir) {
        subtitle = `${fmtNum(node.stats.itemCount)} transcript${node.stats.itemCount === 1 ? '' : 's'}`;
      } else if (node.item) {
        const parts = [];
        if (node.item.managedSessionName) parts.push(`Outpost: ${node.item.managedSessionName}`);
        if (node.item.cwd) parts.push(node.item.cwd);
        else if (node.item.title && node.item.title !== node.name) parts.push(node.item.title);
        subtitle = parts.join(' · ');
      }

      const pillHtml = isDir
        ? dirStatusPill(node.stats, dbAvailable)
        : statusPill(node.item.indexStatus, node.item.db);

      const dbMetricsText = isDir
        ? (node.stats.dbMessages > 0
            ? `${fmtNum(node.stats.dbMessages)} msgs · ${fmtNum(node.stats.dbVectors)} vecs · ~${fmtBytes(node.stats.dbEstimatedBytes)}`
            : '—')
        : (node.item.db
            ? `${fmtNum(node.item.db.messageCount)} msgs · ${fmtNum(node.item.db.embeddingVectors)} vecs · ~${fmtBytes(node.item.db.estimatedDbBytes)}`
            : '—');

      const fbBadge = node.stats.fallbackBytes > 0
        ? `<span class="disk-fb" title="Includes fallback/sibling transcripts">+${fmtBytes(node.stats.fallbackBytes)}</span>`
        : '';

      const hit = (!isDir && state.recall && node.item)
        ? state.recall.hitsByItemId.get(node.item.id)
        : null;
      const hitBadge = hit
        ? `<span class="hit-badge" title="${esc((hit.matchReasons || []).join(', '))}">${
            hit.hitCount > 0
              ? `${fmtNum(hit.hitCount)} hit${hit.hitCount === 1 ? '' : 's'}${hit.userHitCount > 0 ? ` · ${fmtNum(hit.userHitCount)} user` : ''}`
              : esc((hit.matchReasons || ['matched'])[0])
          }</span>`
        : '';
      const snippetLine = hit?.snippet
        ? `<div class="match-snippet" title="${esc(hit.snippet)}">${esc(hit.snippet)}</div>`
        : '';

      rowsHtml.push(`
        <div class="tree-row ${isDir ? 'dir-row' : 'file-row'} ${depth === 0 ? 'root-row' : ''} ${isActive ? 'active' : ''}" data-node-id="${esc(node.id)}" data-kind="${node.kind}">
          <div class="col-name">
            ${guidesHtml}
            <input class="tree-cb" type="checkbox" data-cb-node="${esc(node.id)}" ${checked ? 'checked' : ''} data-indet="${indeterminate ? '1' : '0'}" />
            ${isDir
              ? `<span class="caret" data-toggle="${esc(node.id)}">${isExpanded ? '▾' : '▸'}</span>`
              : '<span class="caret-spacer"></span>'}
            <span class="node-icon">${isDir ? '📁' : (node.item?.storageKind === 'opencode_session' ? '🗄' : '📄')}</span>
            <div class="node-text">
              <div class="node-title" title="${esc(node.path)}">${esc(node.name)}${hitBadge}</div>
              ${subtitle ? `<div class="node-sub" title="${esc(subtitle)}">${esc(subtitle)}</div>` : ''}
              ${snippetLine}
            </div>
          </div>
          <div class="col-tool">${esc(node.tool || 'mixed')}</div>
          <div class="col-disk">
            <div class="disk-line">
              <span>${fmtBytes(node.stats.totalDiskBytes)}</span>
              ${fbBadge}
            </div>
            <div class="size-bar"><div class="size-bar-fill" data-pct="${barPct.toFixed(1)}"></div></div>
          </div>
          <div class="col-db">
            ${pillHtml}
            <div class="db-metrics">${esc(dbMetricsText)}</div>
          </div>
          <div class="col-mod" title="${esc(node.stats.latestModifiedAt || '')}">${esc(fmtRelTime(node.stats.latestModifiedAt))}</div>
        </div>
      `);

      if (isDir && isExpanded) {
        const chList = node.children || [];
        const nextAncestors = depth === 0 ? [false] : [...ancestorsHasMore.slice(0, -1), !isLast, false];
        for (let idx = 0; idx < chList.length; idx++) {
          emit(chList[idx], nextAncestors, idx === chList.length - 1);
        }
      }
    }

    for (let idx = 0; idx < visibleRoots.length; idx++) {
      emit(visibleRoots[idx], [], idx === visibleRoots.length - 1);
    }
    els.treeContainer.innerHTML = rowsHtml.join('');

    // Apply indeterminate states and bar widths via DOM properties (CSP-safe).
    els.treeContainer.querySelectorAll('input.tree-cb[data-indet="1"]').forEach(cb => {
      cb.indeterminate = true;
    });
    els.treeContainer.querySelectorAll('.size-bar-fill[data-pct]').forEach(bar => {
      bar.style.width = `${bar.getAttribute('data-pct')}%`;
    });
  }

  function renderSelectionBar() {
    const count = state.selected.size;
    if (count === 0) {
      els.selectionBar.hidden = true;
      return;
    }
    let diskBytes = 0;
    let dbSources = 0;
    let dbEstBytes = 0;
    for (const id of state.selected) {
      const it = state.itemsById.get(id);
      if (!it) continue;
      diskBytes += it.totalDiskBytes || 0;
      if (it.db) {
        dbSources += 1 + (it.extraDbSourceKeys?.length || 0);
        dbEstBytes += it.db.estimatedDbBytes || 0;
      }
    }
    els.selectionSummary.textContent = `${fmtNum(count)} path${count === 1 ? '' : 's'} selected · ${fmtBytes(diskBytes)} on disk · ${fmtNum(dbSources)} DB source${dbSources === 1 ? '' : 's'} (~${fmtBytes(dbEstBytes)} in DB)`;
    els.selectionBar.hidden = false;
  }

  async function renderInspector() {
    const id = state.activeNodeId;
    const node = id ? state.nodeById.get(id) : null;
    if (!node) {
      els.inspectorEmpty.hidden = false;
      els.inspectorBody.hidden = true;
      return;
    }
    els.inspectorEmpty.hidden = true;
    els.inspectorBody.hidden = false;

    if (node.kind === 'directory') {
      const s = node.stats;
      const leafIds = state.descendantIds.get(node.id) || [];
      const allSel = leafIds.length > 0 && leafIds.every(x => state.selected.has(x));
      els.inspectorBody.innerHTML = `
        <div class="insp-section">
          <div class="insp-title">${esc(node.path)}</div>
          <div>${dirStatusPill(s, state.report?.database?.available)}</div>
          <div class="insp-actions">
            <button id="inspToggleDirBtn" class="btn btn-secondary btn-xs" type="button">${allSel ? 'Deselect all in directory' : `Select all ${fmtNum(leafIds.length)} items`}</button>
          </div>
        </div>
        <div class="insp-section">
          <h4 class="insp-heading">Filesystem Summary</h4>
          <div class="kv-grid">
            <div class="kv-key">Transcripts</div><div class="kv-val">${fmtNum(s.itemCount)}</div>
            <div class="kv-key">Primary Disk</div><div class="kv-val">${fmtBytes(s.diskBytes)}</div>
            <div class="kv-key">Fallback Files</div><div class="kv-val">${fmtBytes(s.fallbackBytes)}</div>
            <div class="kv-key">Total Disk</div><div class="kv-val">${fmtBytes(s.totalDiskBytes)}</div>
            <div class="kv-key">Latest Activity</div><div class="kv-val">${esc(s.latestModifiedAt || '—')}</div>
          </div>
        </div>
        <div class="insp-section">
          <h4 class="insp-heading">Semantic Database Rollup</h4>
          <div class="kv-grid">
            <div class="kv-key">Indexed</div><div class="kv-val">${fmtNum(s.indexedCount)}</div>
            <div class="kv-key">Partial / Text</div><div class="kv-val">${fmtNum(s.partialCount)} / ${fmtNum(s.textOnlyCount)}</div>
            <div class="kv-key">Stale / Unindexed</div><div class="kv-val">${fmtNum(s.staleCount)} / ${fmtNum(s.notIndexedCount)}</div>
            <div class="kv-key">DB Orphans</div><div class="kv-val">${fmtNum(s.dbOrphanCount)}</div>
            <div class="kv-key">Messages</div><div class="kv-val">${fmtNum(s.dbMessages)}</div>
            <div class="kv-key">Chunks (FTS)</div><div class="kv-val">${fmtNum(s.dbChunks)}</div>
            <div class="kv-key">Embedded / Pend</div><div class="kv-val">${fmtNum(s.dbEmbeddedChunks)} / ${fmtNum(s.dbPendingChunks)}</div>
            <div class="kv-key">Vectors (vec0)</div><div class="kv-val">${fmtNum(s.dbVectors)}</div>
            <div class="kv-key">Est. DB Bytes</div><div class="kv-val">~${fmtBytes(s.dbEstimatedBytes)}</div>
          </div>
        </div>
      `;
      document.getElementById('inspToggleDirBtn')?.addEventListener('click', () => {
        if (allSel) leafIds.forEach(x => state.selected.delete(x));
        else leafIds.forEach(x => state.selected.add(x));
        renderTree();
        renderSelectionBar();
        renderInspector();
      });
      return;
    }

    const it = node.item;
    const db = it.db;
    const isSel = state.selected.has(it.id);

    const fbHtml = it.fallbackFiles && it.fallbackFiles.length > 0
      ? `<ul class="fallback-list">${it.fallbackFiles.map(f => `<li>${esc(f.path)} (${fmtBytes(f.bytes)}) — ${esc(f.reason)}</li>`).join('')}</ul>`
      : '';

    const dbSectionHtml = db
      ? `
        <div class="kv-grid">
          <div class="kv-key">Machine</div><div class="kv-val">${esc(db.machineName)} (${esc(db.machineHost || db.machineId)})</div>
          <div class="kv-key">Session ID</div><div class="kv-val">${esc(db.sessionId)}</div>
          <div class="kv-key">Source Key</div><div class="kv-val">${esc(db.sourceKey.slice(0, 20))}…</div>
          <div class="kv-key">Checkpoint</div><div class="kv-val">${db.checkpointOffset != null ? `${fmtBytes(db.checkpointOffset)} / ${fmtBytes(db.checkpointSize || 0)}` : 'none'}</div>
          <div class="kv-key">Messages</div><div class="kv-val">${fmtNum(db.messageCount)}${db.truncatedMessages > 0 ? ` (${fmtNum(db.truncatedMessages)} truncated)` : ''}</div>
          <div class="kv-key">Documents</div><div class="kv-val">${fmtNum(db.documentCount)} (${fmtNum(db.exclusiveDocuments)} exclusive)</div>
          <div class="kv-key">FTS Chunks</div><div class="kv-val">${fmtNum(db.totalChunks)}</div>
          <div class="kv-key">Semantic Chunks</div><div class="kv-val">${fmtNum(db.embeddedChunks)} embedded / ${fmtNum(db.pendingChunks)} pending</div>
          <div class="kv-key">Vectors (384d)</div><div class="kv-val">${fmtNum(db.embeddingVectors)} (${fmtBytes(db.vectorBytes)} raw)</div>
          <div class="kv-key">Est. Reclaim DB</div><div class="kv-val">~${fmtBytes(db.estimatedDbBytes)}</div>
          <div class="kv-key">Time Range</div><div class="kv-val">${esc(db.firstAt?.slice(0, 19) || '—')} → ${esc(db.lastAt?.slice(0, 19) || '—')}</div>
          ${db.outpostSession ? `<div class="kv-key">Outpost Session</div><div class="kv-val">${esc(db.outpostSession)}</div>` : ''}
          ${db.forkedFrom ? `<div class="kv-key">Forked From</div><div class="kv-val">${esc(db.forkedFrom)}</div>` : ''}
        </div>
      `
      : `<div class="kpi-sub">Not present in history.sqlite.</div>`;

    els.inspectorBody.innerHTML = `
      <div class="insp-section">
        <div class="insp-title">${esc(it.path)}</div>
        <div style="display:flex;gap:6px;align-items:center;flex-wrap:wrap">
          ${statusPill(it.indexStatus, db)}
          <span class="pill pill-none">${esc(it.toolLabel)}</span>
          ${it.storageKind === 'opencode_session' ? '<span class="pill pill-remote">SQLite row</span>' : ''}
        </div>
        <div class="insp-actions">
          <button id="inspSelectBtn" class="btn btn-secondary btn-xs" type="button">${isSel ? 'Deselect' : 'Select for delete'}</button>
          <button id="inspRelatedBtn" class="btn btn-secondary btn-xs" type="button" title="Recall all conversations sharing this Outpost session, fork lineage, or working directory">Find Related</button>
          <button id="inspDeleteOneBtn" class="btn btn-danger btn-xs" type="button">Delete this item…</button>
        </div>
      </div>

      <div class="insp-section">
        <h4 class="insp-heading">Filesystem &amp; Session</h4>
        <div class="kv-grid">
          <div class="kv-key">Store Home</div><div class="kv-val">${esc(it.home)}</div>
          ${it.fsPath && it.fsPath !== it.path ? `<div class="kv-key">OS Path</div><div class="kv-val">${esc(it.fsPath)}</div>` : ''}
          <div class="kv-key">Native ID</div><div class="kv-val">${esc(it.nativeId || '—')}</div>
          <div class="kv-key">Working Dir</div><div class="kv-val">${esc(it.cwd || '—')}</div>
          ${it.managedSessionName ? `<div class="kv-key">Outpost Name</div><div class="kv-val">${esc(it.managedSessionName)}</div>` : ''}
          <div class="kv-key">Primary Size</div><div class="kv-val">${it.existsOnDisk ? fmtBytes(it.diskBytes) : 'Missing on disk'}</div>
          <div class="kv-key">Total Disk</div><div class="kv-val">${fmtBytes(it.totalDiskBytes)}</div>
          <div class="kv-key">Modified</div><div class="kv-val">${esc(it.modifiedAt || '—')}</div>
        </div>
        ${fbHtml}
      </div>

      <div class="insp-section">
        <h4 class="insp-heading">Semantic Database Info</h4>
        ${dbSectionHtml}
      </div>

      <div class="insp-section">
        <h4 class="insp-heading">${state.recall?.mode === 'content' ? `Matching Messages ("${esc(state.recall.query)}")` : 'Opening Messages Preview'}</h4>
        <div id="inspPreviewArea" class="kpi-sub">Loading preview…</div>
      </div>
    `;

    document.getElementById('inspSelectBtn')?.addEventListener('click', () => {
      if (state.selected.has(it.id)) state.selected.delete(it.id);
      else state.selected.add(it.id);
      renderTree();
      renderSelectionBar();
      renderInspector();
    });

    document.getElementById('inspDeleteOneBtn')?.addEventListener('click', () => {
      openDeleteModal([it.id]);
    });

    document.getElementById('inspRelatedBtn')?.addEventListener('click', () => {
      runFindRelated(it.id);
    });

    const previewArea = document.getElementById('inspPreviewArea');
    try {
      const q = state.recall?.mode === 'content' ? state.recall.query : '';
      const role = state.recall?.mode === 'content' ? (state.recall.role || 'conversation') : 'conversation';
      const wholeWord = state.recall?.mode === 'content' ? Boolean(state.recall.wholeWord) : true;
      const cacheKey = `${it.id}|${q}|${role}|${wholeWord}`;
      let prev = state.previewCache.get(cacheKey);
      if (!prev) {
        const qs = q
          ? `&q=${encodeURIComponent(q)}&role=${encodeURIComponent(role)}&wholeWord=${wholeWord ? 'true' : 'false'}`
          : '';
        prev = await apiGet(`/api/preview?id=${encodeURIComponent(it.id)}${qs}`);
        state.previewCache.set(cacheKey, prev);
      }
      if (state.activeNodeId !== node.id) return;
      if (!prev.snippets || prev.snippets.length === 0) {
        previewArea.textContent = prev.note || 'No message preview available.';
      } else {
        previewArea.className = 'snippet-list';
        previewArea.innerHTML = prev.snippets.map(s => `
          <div class="snippet-card">
            <div class="snippet-head">
              <span class="snippet-role-${esc(s.role)}">${esc(s.role)}</span>
              <span>${esc(s.timestamp ? s.timestamp.slice(0, 19) : '')}</span>
            </div>
            <div class="snippet-body">${esc(s.text)}${s.truncated ? '…' : ''}</div>
          </div>
        `).join('');
      }
    } catch (err) {
      if (state.activeNodeId === node.id) {
        previewArea.textContent = `Preview failed: ${err.message}`;
      }
    }
  }

  let modalItemIds = [];

  async function openDeleteModal(itemIds) {
    modalItemIds = Array.from(new Set(itemIds));
    if (modalItemIds.length === 0) return;

    const hasDisk = modalItemIds.some(id => state.itemsById.get(id)?.existsOnDisk);
    const hasDb = Boolean(state.report?.database?.available) && modalItemIds.some(id => state.itemsById.get(id)?.db);
    const largeDb = (state.report?.database?.totalFileBytes || 0) >= 256 * 1024 * 1024;

    els.optDeleteFs.checked = hasDisk;
    els.optDeleteFs.disabled = !hasDisk;
    els.optDeleteDb.checked = hasDb;
    els.optDeleteDb.disabled = !hasDb;
    // On large (>256 MiB) DBs, leave VACUUM unchecked by default so batch deletes finish in seconds;
    // users can run 'GC & Vacuum' once at the end.
    els.optVacuum.checked = hasDb && !largeDb;
    els.optVacuum.disabled = !hasDb;

    els.deleteModal.hidden = false;
    await refreshDeletePreview();
  }

  async function refreshDeletePreview() {
    els.confirmDeleteBtn.disabled = true;
    els.deletePreviewBox.textContent = 'Calculating exact filesystem & semantic DB impact…';
    try {
      const prev = await apiPost('/api/delete/preview', {
        itemIds: modalItemIds,
        deleteFilesystem: els.optDeleteFs.checked,
        deleteDatabase: els.optDeleteDb.checked,
        vacuumDb: els.optVacuum.checked,
      });

      const fbCount = prev.filesToDelete.filter(f => f.isFallback).length;
      const primaryCount = prev.filesToDelete.length - fbCount;

      const warnHtml = (prev.warnings || [])
        .map(w => `<div class="preview-warn">${esc(w)}</div>`)
        .join('');

      const filesHtml = prev.filesToDelete.length > 0
        ? `<div class="preview-file-list">
            ${prev.filesToDelete.slice(0, 200).map(f => `
              <div class="preview-file-row ${f.isFallback ? 'is-fb' : ''}">
                <span title="${esc(f.reason)}">${f.isFallback ? '[fallback] ' : ''}${esc(f.path)}</span>
                <span>${fmtBytes(f.bytes)}</span>
              </div>
            `).join('')}
            ${prev.filesToDelete.length > 200 ? `<div class="preview-file-row">… and ${prev.filesToDelete.length - 200} more files</div>` : ''}
          </div>`
        : '';

      els.deletePreviewBox.innerHTML = `
        ${warnHtml}
        <div class="preview-stats">
          <div class="preview-stat">
            <div class="preview-stat-label">Filesystem Deletion</div>
            <div class="preview-stat-val">${fmtBytes(prev.totalDiskBytes)}</div>
            <div class="kpi-sub">${fmtNum(primaryCount)} primary + ${fmtNum(fbCount)} fallback files${prev.opencodeSessions.length ? ` + ${prev.opencodeSessions.length} OpenCode DB rows` : ''}</div>
          </div>
          <div class="preview-stat">
            <div class="preview-stat-label">Semantic DB Cleanup</div>
            <div class="preview-stat-val">~${fmtBytes(prev.dbEstimatedReclaimBytes)}</div>
            <div class="kpi-sub">${fmtNum(prev.dbSourcesToDelete)} sources · ${fmtNum(prev.dbMessagesToDelete)} msgs · ${fmtNum(prev.dbExclusiveDocuments)} docs · ${fmtNum(prev.dbExclusiveChunks)} chunks · ${fmtNum(prev.dbExclusiveVectors)} vecs</div>
          </div>
        </div>
        ${filesHtml}
      `;

      const nothingToDo = prev.filesToDelete.length === 0 && prev.opencodeSessions.length === 0 && prev.dbSourcesToDelete === 0;
      els.confirmDeleteBtn.disabled = nothingToDo || state.busy;
    } catch (err) {
      els.deletePreviewBox.innerHTML = `<div class="preview-warn">Preview error: ${esc(err.message)}</div>`;
    }
  }

  async function confirmDelete() {
    if (state.busy || modalItemIds.length === 0) return;
    state.busy = true;
    els.confirmDeleteBtn.disabled = true;
    els.confirmDeleteBtn.textContent = 'Deleting…';
    try {
      const data = await apiPost('/api/delete', {
        itemIds: modalItemIds,
        deleteFilesystem: els.optDeleteFs.checked,
        deleteDatabase: els.optDeleteDb.checked,
        vacuumDb: els.optVacuum.checked,
      });
      els.deleteModal.hidden = true;
      modalItemIds.forEach(id => state.selected.delete(id));
      applyReport(data.scan, false);

      const rep = data.report;
      const dbFreed = Math.max(0, (rep.dbBytesBefore || 0) - (rep.dbBytesAfter || 0));
      const parts = [];
      if (rep.deletedFiles + rep.deletedFallbackFiles > 0) {
        parts.push(`Deleted ${rep.deletedFiles} files (+${rep.deletedFallbackFiles} fallback), freed ${fmtBytes(rep.diskBytesFreed)} on disk`);
      }
      if (rep.opencodeSessionsDeleted > 0) {
        parts.push(`removed ${rep.opencodeSessionsDeleted} OpenCode session(s)`);
      }
      if (rep.dbSourcesDeleted > 0) {
        parts.push(`removed ${rep.dbSourcesDeleted} DB sources / ${fmtNum(rep.dbMessagesDeleted)} msgs / ${fmtNum(rep.dbChunksDeleted)} chunks / ${fmtNum(rep.dbVectorsDeleted)} vecs (DB ${fmtBytes(rep.dbBytesBefore)} → ${fmtBytes(rep.dbBytesAfter)}, saved ${fmtBytes(dbFreed)})`);
      }
      if (rep.warnings?.length) parts.push(`Note: ${rep.warnings.join('; ')}`);
      if (rep.errors?.length) parts.push(`Errors: ${rep.errors.join('; ')}`);
      showToast(parts.join(' · ') || 'Delete complete.', (rep.errors?.length || 0) > 0);
    } catch (err) {
      showToast(`Delete failed: ${err.message}`, true);
    } finally {
      state.busy = false;
      els.confirmDeleteBtn.textContent = 'Permanently Delete';
      els.confirmDeleteBtn.disabled = false;
    }
  }

  async function doRescan(opts = {}) {
    if (state.busy) return;
    state.busy = true;
    els.rescanBtn.disabled = true;
    els.loadDbBtn.disabled = true;
    els.rescanBtn.textContent = 'Scanning…';
    try {
      const report = await apiPost('/api/rescan', opts);
      applyReport(report, Boolean(opts.expandRoots));
    } catch (err) {
      showToast(`Rescan failed: ${err.message}`, true);
    } finally {
      state.busy = false;
      els.rescanBtn.disabled = false;
      els.loadDbBtn.disabled = false;
      els.rescanBtn.textContent = 'Rescan';
    }
  }

  async function doGcVacuum() {
    if (state.busy) return;
    state.busy = true;
    els.gcBtn.disabled = true;
    els.gcBtn.textContent = 'Running GC & VACUUM…';
    try {
      const data = await apiPost('/api/db/gc', {});
      applyReport(data.scan, false);
      const gc = data.gc;
      const saved = Math.max(0, (gc.dbBytesBefore || 0) - (gc.dbBytesAfter || 0));
      let msg = `GC removed ${fmtNum(gc.orphanDocumentsDeleted)} orphan docs, ${fmtNum(gc.orphanChunksDeleted)} orphan chunks, ${fmtNum(gc.orphanVectorsDeleted)} vectors · DB ${fmtBytes(gc.dbBytesBefore)} → ${fmtBytes(gc.dbBytesAfter)} (saved ${fmtBytes(saved)})`;
      if (gc.warnings?.length) msg += ` · ${gc.warnings.join('; ')}`;
      showToast(msg, Boolean(gc.warnings?.length));
    } catch (err) {
      showToast(`GC & Vacuum failed: ${err.message}`, true);
    } finally {
      state.busy = false;
      renderHeaderAndKpis();
    }
  }

  // Event listeners
  els.rescanBtn.addEventListener('click', () => doRescan({}));
  els.loadDbBtn.addEventListener('click', () => {
    doRescan({ historyDb: els.dbPathInput.value.trim(), expandRoots: true });
  });
  els.dbPathInput.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') doRescan({ historyDb: els.dbPathInput.value.trim(), expandRoots: true });
  });
  els.machineSelect.addEventListener('change', () => {
    doRescan({ machineId: els.machineSelect.value });
  });
  els.gcBtn.addEventListener('click', doGcVacuum);

  function setActiveTab(tab) {
    state.activeTab = tab;
    els.tabFs.classList.toggle('active', tab === 'fs');
    els.tabProject.classList.toggle('active', tab === 'project');
    els.tabDate.classList.toggle('active', tab === 'date');
    els.tabDbOnly.classList.toggle('active', tab === 'db_only');
    if (tab === 'date' && state.sortBy === 'disk_desc') {
      state.sortBy = 'mod_asc';
      els.sortSelect.value = 'mod_asc';
    }
    renderTree();
  }

  els.tabFs.addEventListener('click', () => setActiveTab('fs'));
  els.tabProject.addEventListener('click', () => setActiveTab('project'));
  els.tabDate.addEventListener('click', () => setActiveTab('date'));
  els.tabDbOnly.addEventListener('click', () => setActiveTab('db_only'));

  els.expandAllBtn.addEventListener('click', () => {
    function addAll(nodes) {
      for (const n of nodes || []) {
        if (n.kind === 'directory') {
          state.expanded.add(n.id);
          addAll(n.children);
        }
      }
    }
    addAll(getActiveRawTree());
    renderTree();
  });
  els.collapseAllBtn.addEventListener('click', () => {
    state.expanded.clear();
    renderTree();
  });

  async function runContentSearch() {
    const q = els.searchInput.value.trim();
    if (!q) {
      state.recall = null;
      renderTree();
      renderInspector();
      return;
    }
    const role = els.searchRoleSelect.value || 'conversation';
    const includeLineage = els.searchLineageCheck.checked;
    const wholeWord = els.searchWholeWordCheck.checked;
    els.contentSearchBtn.disabled = true;
    els.contentSearchBtn.textContent = 'Searching…';
    try {
      const url = `/api/search?q=${encodeURIComponent(q)}&role=${encodeURIComponent(role)}&includeLineage=${includeLineage ? 'true' : 'false'}&wholeWord=${wholeWord ? 'true' : 'false'}`;
      const resp = await apiGet(url);
      const map = new Map();
      for (const h of resp.hits || []) {
        map.set(h.itemId, h);
      }
      const roleLabel = role === 'user' ? 'user prompts' : (role === 'all' ? 'all msgs' : 'user+assistant');
      state.recall = {
        mode: 'content',
        query: resp.query,
        role,
        wholeWord,
        label: `Content recall "${resp.query}" (${roleLabel}${wholeWord ? ', exact word' : ''}${includeLineage ? ' + lineage' : ''}): ${fmtNum(resp.totalMatchedItems)} conversation${resp.totalMatchedItems === 1 ? '' : 's'} matched in ${resp.durationMs} ms`,
        hitsByItemId: map,
      };
      state.sortBy = 'hits_desc';
      els.sortSelect.value = 'hits_desc';
      if (resp.warnings?.length) showToast(resp.warnings.join('; '), true);
      renderTree();
      renderInspector();
    } catch (err) {
      showToast(`Content search failed: ${err.message}`, true);
    } finally {
      els.contentSearchBtn.disabled = false;
      els.contentSearchBtn.textContent = 'Search Content';
    }
  }

  async function runFindRelated(itemId) {
    try {
      const resp = await apiGet(`/api/related?id=${encodeURIComponent(itemId)}`);
      const map = new Map();
      for (const r of resp.lineageAndSession || []) {
        map.set(r.itemId, { itemId: r.itemId, hitCount: 0, userHitCount: 0, matchReasons: r.reasons, snippet: null });
      }
      // Include same-cwd matches automatically when cwd isn't huge (<= 40), or always if lineage has only 1 item.
      const includeCwd = resp.sameCwd && resp.sameCwd.length > 0 && (resp.sameCwd.length <= 40 || map.size <= 1);
      if (includeCwd) {
        for (const r of resp.sameCwd) {
          if (!map.has(r.itemId)) {
            map.set(r.itemId, { itemId: r.itemId, hitCount: 0, userHitCount: 0, matchReasons: r.reasons, snippet: null });
          }
        }
      }
      const linCount = (resp.lineageAndSession || []).length;
      const cwdCount = (resp.sameCwd || []).length;
      state.recall = {
        mode: 'related',
        label: `Related conversations: ${linCount} in session/fork lineage${includeCwd ? ` + ${cwdCount} in ${resp.cwd}` : (cwdCount > 0 ? ` (${cwdCount} others share ${resp.cwd})` : '')}`,
        hitsByItemId: map,
      };
      renderTree();
      renderInspector();
    } catch (err) {
      showToast(`Find related failed: ${err.message}`, true);
    }
  }

  els.searchInput.addEventListener('input', () => {
    state.search = els.searchInput.value.trim();
    if (!state.search && state.recall?.mode === 'content') {
      state.recall = null;
    }
    renderTree();
  });
  els.searchInput.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      runContentSearch();
    }
  });
  els.contentSearchBtn.addEventListener('click', runContentSearch);
  els.clearRecallBtn.addEventListener('click', () => {
    state.recall = null;
    state.search = '';
    state.dateAfter = '';
    state.dateBefore = '';
    els.searchInput.value = '';
    els.dateAfterInput.value = '';
    els.dateBeforeInput.value = '';
    if (state.sortBy === 'hits_desc') {
      state.sortBy = 'disk_desc';
      els.sortSelect.value = 'disk_desc';
    }
    renderTree();
    renderInspector();
  });
  els.selectRecalledBtn.addEventListener('click', () => {
    const visibleIds = collectLeafIdsFromNodes(filterAndSortNodes(getActiveRawTree()));
    for (const id of visibleIds) state.selected.add(id);
    renderTree();
    renderSelectionBar();
    renderInspector();
  });

  els.dateAfterInput.addEventListener('change', () => {
    state.dateAfter = els.dateAfterInput.value;
    renderTree();
  });
  els.dateBeforeInput.addEventListener('change', () => {
    state.dateBefore = els.dateBeforeInput.value;
    renderTree();
  });
  els.clearDateBtn.addEventListener('click', () => {
    state.dateAfter = '';
    state.dateBefore = '';
    els.dateAfterInput.value = '';
    els.dateBeforeInput.value = '';
    renderTree();
  });

  document.querySelectorAll('[data-date-preset]').forEach(btn => {
    btn.addEventListener('click', () => {
      const preset = btn.getAttribute('data-date-preset');
      const days = preset === 'old90' ? 90 : (preset === 'old60' ? 60 : 30);
      const cutoff = new Date(Date.now() - days * 86400 * 1000);
      state.dateAfter = '';
      state.dateBefore = fmtLocalDateInput(cutoff);
      els.dateAfterInput.value = '';
      els.dateBeforeInput.value = state.dateBefore;
      renderTree();
    });
  });
  els.toolFilter.addEventListener('change', () => {
    state.toolFilter = els.toolFilter.value;
    renderTree();
  });
  els.statusFilter.addEventListener('change', () => {
    state.statusFilter = els.statusFilter.value;
    renderTree();
  });
  els.sortSelect.addEventListener('change', () => {
    state.sortBy = els.sortSelect.value;
    renderTree();
  });

  els.toolChips.addEventListener('click', (e) => {
    const chip = e.target.closest('.tool-chip');
    if (!chip) return;
    const t = chip.getAttribute('data-tool');
    state.toolFilter = state.toolFilter === t ? '' : t;
    els.toolFilter.value = state.toolFilter;
    renderTree();
  });

  els.selectOrphansBtn.addEventListener('click', () => {
    for (const [id, it] of state.itemsById.entries()) {
      if (it.indexStatus === 'db_orphan') state.selected.add(id);
    }
    setActiveTab('db_only');
    renderSelectionBar();
  });

  document.querySelectorAll('[data-quick]').forEach(btn => {
    btn.addEventListener('click', () => {
      const mode = btn.getAttribute('data-quick');
      if (mode === 'clear') {
        state.selected.clear();
        renderTree();
        renderSelectionBar();
        renderInspector();
        return;
      }
      const visibleIds = collectLeafIdsFromNodes(filterAndSortNodes(getActiveRawTree()));
      const now = Date.now();
      for (const id of visibleIds) {
        const it = state.itemsById.get(id);
        if (!it) continue;
        if (mode === 'all_visible') state.selected.add(id);
        else if (mode === 'large50' && it.totalDiskBytes >= 50 * 1024 * 1024) state.selected.add(id);
        else if (mode === 'large10' && it.totalDiskBytes >= 10 * 1024 * 1024) state.selected.add(id);
        else if (mode === 'not_indexed' && it.indexStatus === 'not_indexed') state.selected.add(id);
        else if (mode === 'old30') {
          const ts = Date.parse(it.modifiedAt || '');
          if (!Number.isNaN(ts) && now - ts >= 30 * 86400 * 1000) state.selected.add(id);
        }
      }
      renderTree();
      renderSelectionBar();
      renderInspector();
    });
  });

  els.treeContainer.addEventListener('click', (e) => {
    const cb = e.target.closest('input.tree-cb');
    if (cb) {
      e.stopPropagation();
      const nodeId = cb.getAttribute('data-cb-node');
      const node = state.nodeById.get(nodeId);
      if (!node) return;
      const leafIds = node.kind === 'directory'
        ? collectLeafIdsFromNodes(filterAndSortNodes([node]))
        : [node.item.id];
      if (cb.checked) leafIds.forEach(id => state.selected.add(id));
      else leafIds.forEach(id => state.selected.delete(id));
      renderTree();
      renderSelectionBar();
      renderInspector();
      return;
    }

    const toggle = e.target.closest('[data-toggle]');
    if (toggle) {
      e.stopPropagation();
      const nodeId = toggle.getAttribute('data-toggle');
      if (state.expanded.has(nodeId)) state.expanded.delete(nodeId);
      else state.expanded.add(nodeId);
      renderTree();
      return;
    }

    const row = e.target.closest('.tree-row');
    if (!row) return;
    const nodeId = row.getAttribute('data-node-id');
    const kind = row.getAttribute('data-kind');
    if (kind === 'directory' && state.activeNodeId === nodeId) {
      if (state.expanded.has(nodeId)) state.expanded.delete(nodeId);
      else state.expanded.add(nodeId);
    }
    state.activeNodeId = nodeId;
    renderTree();
    renderInspector();
  });

  els.clearSelectionBtn.addEventListener('click', () => {
    state.selected.clear();
    renderTree();
    renderSelectionBar();
    renderInspector();
  });
  els.reviewDeleteBtn.addEventListener('click', () => {
    openDeleteModal(Array.from(state.selected));
  });

  els.closeModalBtn.addEventListener('click', () => { els.deleteModal.hidden = true; });
  els.cancelDeleteBtn.addEventListener('click', () => { els.deleteModal.hidden = true; });
  els.deleteModal.addEventListener('click', (e) => {
    if (e.target === els.deleteModal) els.deleteModal.hidden = true;
  });
  els.optDeleteFs.addEventListener('change', refreshDeletePreview);
  els.optDeleteDb.addEventListener('change', () => {
    els.optVacuum.disabled = !els.optDeleteDb.checked;
    if (!els.optDeleteDb.checked) els.optVacuum.checked = false;
    refreshDeletePreview();
  });
  els.optVacuum.addEventListener('change', refreshDeletePreview);
  els.confirmDeleteBtn.addEventListener('click', confirmDelete);

  // Initial load
  apiGet('/api/scan')
    .then(report => applyReport(report, true))
    .catch(err => {
      els.treeContainer.innerHTML = `<div class="empty-state">Failed to load scan: ${esc(err.message)}</div>`;
    });
})();

//! Coordinated scanning, cross-referencing (disk ↔ semantic DB), dry-run deletion preview,
//! and safe execution across local + Windows-UNC WSL transcripts, fallback files,
//! OpenCode SQLite, and `history.sqlite`.

use crate::db::{
    active_drvfs_wal_bytes, delete_sources_and_gc, detect_local_machine_id_from_outpost_db,
    discover_history_dbs, discover_wsl_targets, empty_overview, inspect_database,
    preview_db_deletion, preview_db_source, preview_db_source_matches, search_sources_content,
};
use crate::model::{
    ContentSearchResponse, DbSourceInfo, DeleteFileEntry, DeletePreview, DeleteReport,
    DeleteRequest, HistoryItem, IndexStatus, ItemPreview, RelatedItem, RelatedResponse,
    ScanReport, SearchItemHit, StorageKind, TreeStats, WslBridgeRef,
};
use crate::scanner::{
    discover_local_roots, discover_wsl_roots, linux_path_to_unc, machine_source_id,
    managed_owner_index_local, managed_owner_index_wsl, preview_disk_transcript,
    read_machine_state, resolve_wsl_unc_root, scan_roots, server_source_key,
};
use crate::tree::build_filesystem_tree;
use crate::wsl_bridge::{
    invoke_wsl_delete, invoke_wsl_preview, invoke_wsl_scan, probe_wsl_helper, BridgeDeleteFile,
    BridgeDeleteOpencode, BridgeDeleteRequest,
};
use anyhow::Result;
use outpost_machine::harnesses::get_harness;
use outpost_machine::stores::confined;
use outpost_protocol::harness::HarnessId;
use rusqlite::{Connection, OpenFlags};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ManagerConfig {
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub history_db: Option<PathBuf>,
    pub machine_id: Option<String>,
}

/// Live in-memory snapshot of the latest scan so previews & deletions validate against exact scanned items.
#[derive(Debug, Clone)]
pub struct ScanSnapshot {
    pub report: ScanReport,
    pub items_by_id: HashMap<String, HistoryItem>,
    pub active_history_db: Option<PathBuf>,
}

pub fn run_scan(cfg: &ManagerConfig) -> ScanSnapshot {
    let started = Instant::now();
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let machine_state = read_machine_state(&cfg.state_dir, false);

    // 1. Resolve & inspect history.sqlite FIRST so we know all enrolled machines & DB keys.
    let discovered = discover_history_dbs(&cfg.data_dir);
    let mut candidate_strings: Vec<String> = discovered
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let active_db = cfg
        .history_db
        .clone()
        .or_else(|| discovered.first().cloned());
    if let Some(ref explicit) = cfg.history_db {
        let s = explicit.to_string_lossy().into_owned();
        if !candidate_strings.contains(&s) {
            candidate_strings.insert(0, s);
        }
    }

    let db_parent_dir = active_db
        .as_deref()
        .and_then(Path::parent)
        .unwrap_or(&cfg.data_dir);
    let detected_local_machine_id = detect_local_machine_id_from_outpost_db(db_parent_dir)
        .or_else(|| detect_local_machine_id_from_outpost_db(&cfg.data_dir))
        .or_else(|| machine_state.target_id.clone());

    let mut warnings = Vec::new();
    let (db_overview, db_sources) = match active_db.as_ref() {
        Some(path) if path.is_file() => {
            let insp = inspect_database(
                path,
                candidate_strings,
                cfg.machine_id.as_deref(),
                detected_local_machine_id.as_deref(),
            );
            if let Some(ref e) = insp.overview.error {
                warnings.push(format!("History DB error: {e}"));
            }
            warnings.extend(insp.warnings);
            (insp.overview, insp.sources)
        }
        Some(path) => {
            let mut ov = empty_overview(candidate_strings, detected_local_machine_id.as_deref());
            ov.path = Some(path.to_string_lossy().into_owned());
            ov.error = Some(format!("History database not found at {}", path.display()));
            warnings.push(format!("History database not found at {}", path.display()));
            (ov, Vec::new())
        }
        None => {
            warnings.push(format!(
                "No Outpost history.sqlite found under {}. Showing filesystem transcripts only — pass --history-db <PATH> to link a semantic database.",
                cfg.data_dir.display()
            ));
            (
                empty_overview(candidate_strings, detected_local_machine_id.as_deref()),
                Vec::new(),
            )
        }
    };

    let selected_machine = db_overview.selected_machine_id.clone();
    let local_machine_id = db_overview
        .detected_local_machine_id
        .clone()
        .or_else(|| detected_local_machine_id.clone());

    // Index DB sources by exact `sources.id` AND fallback `(machine_id, tool, path)`.
    let mut db_by_key: HashMap<String, usize> = HashMap::with_capacity(db_sources.len());
    let mut db_by_tool_path: HashMap<(String, String), Vec<usize>> = HashMap::new();
    let mut known_db_keys: HashSet<String> = HashSet::with_capacity(db_sources.len());
    for (idx, src) in db_sources.iter().enumerate() {
        known_db_keys.insert(src.source_key.clone());
        db_by_key.insert(src.source_key.clone(), idx);
        if !src.path.is_empty() {
            db_by_tool_path
                .entry((src.tool.clone(), src.path.clone()))
                .or_default()
                .push(idx);
        }
    }

    // 2. Discover & scan local roots + (on Windows) any enrolled WSL distros via \\wsl.localhost\.
    let mut all_roots = Vec::new();
    let mut disk_items = Vec::new();
    let mut scanned_machine_ids: HashSet<String> = HashSet::new();

    let scan_local = selected_machine.is_none()
        || local_machine_id
            .as_deref()
            .is_none_or(|loc| selected_machine.as_deref() == Some(loc));

    if scan_local {
        let local_label = if cfg!(windows)
            && db_overview
                .machines
                .iter()
                .any(|m| m.host.starts_with("wsl:"))
        {
            Some("Windows".to_owned())
        } else {
            None
        };
        let local_roots = discover_local_roots(
            &machine_state,
            &env,
            local_machine_id.clone(),
            local_label,
        );
        let owners = managed_owner_index_local(&machine_state, &env);
        let items = scan_roots(&local_roots, &owners, &known_db_keys);
        if let Some(ref lid) = local_machine_id {
            scanned_machine_ids.insert(lid.clone());
        }
        all_roots.extend(local_roots.into_iter().map(|(r, _)| r));
        disk_items.extend(items);
    }

    if cfg!(windows) {
        let wsl_targets = discover_wsl_targets(db_parent_dir, &db_overview.machines);
        for wsl in wsl_targets {
            if selected_machine
                .as_deref()
                .is_some_and(|sel| sel != wsl.machine_id)
            {
                continue;
            }
            let label = format!("WSL: {}", wsl.distro);
            if let Some(helper_path) = probe_wsl_helper(&wsl.distro, &wsl.user) {
                let bridge = WslBridgeRef {
                    distro: wsl.distro.clone(),
                    user: wsl.user.clone(),
                    helper_path,
                };
                match invoke_wsl_scan(&bridge, &wsl.machine_id, &label, &known_db_keys) {
                    Ok(resp) => {
                        scanned_machine_ids.insert(wsl.machine_id.clone());
                        all_roots.extend(resp.roots);
                        disk_items.extend(resp.items);
                        continue;
                    }
                    Err(err) => {
                        warnings.push(format!(
                            "WSL bridge scan for '{}' ({}) failed ({err}); falling back to UNC.",
                            wsl.distro, wsl.name
                        ));
                    }
                }
            }
            if let Some(unc_root) = resolve_wsl_unc_root(&wsl.distro) {
                let linux_user_home = if wsl.user == "root" {
                    "/root".to_owned()
                } else {
                    format!("/home/{}", wsl.user)
                };
                let home_unc = linux_path_to_unc(&unc_root, &linux_user_home);
                match fs::read_dir(&home_unc) {
                    Ok(_) => {
                        let (wsl_roots, wsl_state) = discover_wsl_roots(&wsl, &unc_root);
                        let owners = managed_owner_index_wsl(&wsl_state, &wsl.user);
                        let items = scan_roots(&wsl_roots, &owners, &known_db_keys);
                        scanned_machine_ids.insert(wsl.machine_id.clone());
                        all_roots.extend(wsl_roots.into_iter().map(|(r, _)| r));
                        disk_items.extend(items);
                    }
                    Err(err) => {
                        warnings.push(format!(
                            "Cannot read WSL home '{}' via {} ({err}). Install the Linux binary at {}/.outpost/tools/outpost-history-manager inside '{}' so Windows can scan & delete '{}' transcripts directly.",
                            linux_user_home,
                            home_unc.display(),
                            linux_user_home,
                            wsl.distro,
                            wsl.user
                        ));
                    }
                }
            } else {
                warnings.push(format!(
                    "WSL distro '{}' ({}) is not currently accessible via \\\\wsl.localhost\\{} — start WSL to inspect its disk files.",
                    wsl.distro, wsl.name, wsl.distro
                ));
            }
        }
    }

    // 3. Cross-reference every disk item against `history.sqlite`.
    let mut matched_db_indices: HashSet<usize> = HashSet::new();

    if db_overview.available {
        for item in &mut disk_items {
            let src_id = machine_source_id(&item.tool, &item.home, &item.path);
            let mut matches: Vec<usize> = Vec::new();

            // 1. Prefer exact `(item.machine_id, source_id)` match.
            if let Some(ref mid) = item.machine_id {
                let key = server_source_key(mid, &src_id);
                if let Some(&idx) = db_by_key.get(&key) {
                    matches.push(idx);
                }
            }
            // 2. Otherwise try `(selected_machine, source_id)` or any machine in scope.
            if matches.is_empty() {
                if let Some(ref mid) = selected_machine {
                    let key = server_source_key(mid, &src_id);
                    if let Some(&idx) = db_by_key.get(&key) {
                        matches.push(idx);
                    }
                } else {
                    for m in &db_overview.machines {
                        let key = server_source_key(&m.id, &src_id);
                        if let Some(&idx) = db_by_key.get(&key) {
                            matches.push(idx);
                        }
                    }
                }
            }
            // 3. Fallback match by `(tool, path)` within item's machine scope.
            if matches.is_empty()
                && let Some(cands) = db_by_tool_path.get(&(item.tool.clone(), item.path.clone()))
            {
                for &idx in cands {
                    let mid_ok = item
                        .machine_id
                        .as_deref()
                        .or(selected_machine.as_deref())
                        .is_none_or(|wanted| wanted == db_sources[idx].machine_id);
                    if mid_ok {
                        matches.push(idx);
                    }
                }
            }

            if let Some(&primary_idx) = matches.first() {
                for &i in &matches {
                    matched_db_indices.insert(i);
                }
                let primary = db_sources[primary_idx].clone();
                let extra_keys: Vec<String> = matches[1..]
                    .iter()
                    .map(|&i| db_sources[i].source_key.clone())
                    .collect();

                if item.native_id.is_none() && !primary.native_id.is_empty() {
                    item.native_id = Some(primary.native_id.clone());
                }
                if item.cwd.is_none() && !primary.cwd.is_empty() {
                    item.cwd = Some(primary.cwd.clone());
                }
                if item.title.is_none() && !primary.title.is_empty() {
                    item.title = Some(primary.title.clone());
                }
                if item.managed_session_id.is_none() {
                    item.managed_session_id = primary.outpost_session.clone();
                }

                item.index_status = classify_disk_item_status(item, &primary);
                item.db = Some(primary);
                item.extra_db_source_keys = extra_keys;
            } else {
                item.index_status = IndexStatus::NotIndexed;
            }
        }
    }

    // 4. Build DB-only items (orphans on scanned machines + remote/unscanned machine entries).
    let mut db_only_items: Vec<HistoryItem> = Vec::new();
    for (idx, src) in db_sources.into_iter().enumerate() {
        if matched_db_indices.contains(&idx) {
            continue;
        }
        if selected_machine
            .as_deref()
            .is_some_and(|sel| sel != src.machine_id)
        {
            continue;
        }
        let was_scanned = scanned_machine_ids.contains(&src.machine_id)
            || local_machine_id
                .as_deref()
                .is_some_and(|loc| loc == src.machine_id);
        let status = if was_scanned {
            IndexStatus::DbOrphan
        } else {
            IndexStatus::RemoteMachine
        };
        let tool_label = HarnessId::from_str_id(&src.tool)
            .map(|h| get_harness(h).definition().label.clone())
            .unwrap_or_else(|| src.tool.clone());
        let display_path = if !src.path.is_empty() {
            src.path.clone()
        } else {
            format!("<unknown>/{}", src.native_id)
        };
        let display_home = if !src.home.is_empty() {
            src.home.clone()
        } else {
            format!("machine:{}", src.machine_name)
        };
        let machine_label = if db_overview.machines.len() > 1 {
            Some(src.machine_name.clone())
        } else {
            None
        };
        db_only_items.push(HistoryItem {
            id: format!("db:{}", src.source_key),
            tool: src.tool.clone(),
            tool_label,
            home: display_home.clone(),
            path: display_path.clone(),
            fs_home: display_home,
            fs_path: display_path,
            machine_id: Some(src.machine_id.clone()),
            machine_label,
            wsl_bridge: None,
            storage_kind: StorageKind::DbOnly,
            exists_on_disk: false,
            disk_bytes: 0,
            fallback_bytes: 0,
            fallback_files: Vec::new(),
            total_disk_bytes: 0,
            modified_raw: src.checkpoint_modified.clone(),
            modified_at: src.last_at.clone().or_else(|| src.first_at.clone()),
            native_id: (!src.native_id.is_empty()).then_some(src.native_id.clone()),
            title: (!src.title.is_empty()).then_some(src.title.clone()),
            cwd: (!src.cwd.is_empty()).then_some(src.cwd.clone()),
            managed_session_id: src.outpost_session.clone(),
            managed_session_name: None,
            index_status: status,
            db: Some(src),
            extra_db_source_keys: Vec::new(),
        });
    }

    let mut summary = TreeStats::default();
    let mut by_tool: BTreeMap<String, TreeStats> = BTreeMap::new();
    let mut items_by_id: HashMap<String, HistoryItem> =
        HashMap::with_capacity(disk_items.len() + db_only_items.len());

    for item in disk_items.iter().chain(db_only_items.iter()) {
        summary.add_item(item);
        by_tool.entry(item.tool.clone()).or_default().add_item(item);
        items_by_id.insert(item.id.clone(), item.clone());
    }

    let filesystem_tree = build_filesystem_tree(&disk_items, "fsdir");
    let db_only_tree = build_filesystem_tree(&db_only_items, "dbdir");
    let total_items = items_by_id.len();
    let scan_duration_ms = started.elapsed().as_millis() as u64;

    let active_history_db = active_db.filter(|p| p.is_file() && db_overview.available);

    ScanSnapshot {
        report: ScanReport {
            scanned_at: jiff::Timestamp::now().to_string(),
            scan_duration_ms,
            data_dir: cfg.data_dir.to_string_lossy().into_owned(),
            state_dir: cfg.state_dir.to_string_lossy().into_owned(),
            roots: all_roots,
            database: db_overview,
            summary,
            by_tool,
            filesystem_tree,
            db_only_tree,
            total_items,
            warnings,
        },
        items_by_id,
        active_history_db,
    }
}

fn mtime_differs(disk_mod: &str, cp_mod: &str, remapped_unc: bool) -> bool {
    if disk_mod == cp_mod {
        return false;
    }
    if remapped_unc
        && let (Ok(a), Ok(b)) = (disk_mod.parse::<i128>(), cp_mod.parse::<i128>())
    {
        // Windows FILETIME over \\wsl.localhost has 100ns resolution vs Linux 1ns resolution.
        return a.abs_diff(b) > 1_000_000_000;
    }
    true
}

fn classify_disk_item_status(item: &HistoryItem, db: &DbSourceInfo) -> IndexStatus {
    let remapped = item.fs_home != item.home;
    let stale = match (
        item.storage_kind,
        item.modified_raw.as_deref(),
        db.checkpoint_modified.as_deref(),
        db.checkpoint_source_size,
        db.checkpoint_offset,
        db.checkpoint_size,
    ) {
        (StorageKind::File, Some(disk_mod), Some(cp_mod), Some(cp_src_size), _, _)
            if item.disk_bytes != cp_src_size || mtime_differs(disk_mod, cp_mod, remapped) =>
        {
            true
        }
        (StorageKind::OpencodeSession, Some(disk_mod), Some(cp_mod), _, _, _)
            if mtime_differs(disk_mod, cp_mod, remapped) =>
        {
            true
        }
        (_, _, _, _, Some(off), Some(sz)) if off < sz => true,
        _ => false,
    };

    if db.searchable_chunks > 0 {
        if db.embedded_chunks == 0 && db.pending_chunks > 0 {
            return IndexStatus::TextOnly;
        }
        if db.pending_chunks > 0 {
            return IndexStatus::Partial;
        }
    }
    if stale {
        return IndexStatus::Stale;
    }
    if db.checkpoint_offset.is_none() && db.message_count == 0 {
        return IndexStatus::Partial;
    }
    IndexStatus::Indexed
}

/// Preview message snippets for a single scanned item (from `history.sqlite` when indexed, or disk).
/// If `query` is provided and the item is indexed, returns the matching messages instead of opening messages.
pub fn preview_item(snapshot: &ScanSnapshot, item_id: &str) -> Result<ItemPreview> {
    preview_item_with_query(snapshot, item_id, None, "conversation", true)
}

pub fn preview_item_with_query(
    snapshot: &ScanSnapshot,
    item_id: &str,
    query: Option<&str>,
    role_filter: &str,
    whole_word: bool,
) -> Result<ItemPreview> {
    let item = snapshot
        .items_by_id
        .get(item_id)
        .ok_or_else(|| anyhow::anyhow!("Item not found: {item_id}"))?;

    if let (Some(db_path), Some(db_info)) = (&snapshot.active_history_db, &item.db)
        && db_info.message_count > 0
    {
        if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty())
            && let Ok((matched_cnt, snippets)) = preview_db_source_matches(
                db_path,
                &db_info.source_key,
                q,
                role_filter,
                whole_word,
                8,
            )
            && !snippets.is_empty()
        {
            return Ok(ItemPreview {
                item_id: item.id.clone(),
                source: "history.sqlite (matches)".to_owned(),
                total_messages: Some(matched_cnt),
                snippets,
                note: None,
            });
        }
        if let Ok((total, snippets)) = preview_db_source(db_path, &db_info.source_key, 8) {
            return Ok(ItemPreview {
                item_id: item.id.clone(),
                source: "history.sqlite".to_owned(),
                total_messages: Some(total),
                snippets,
                note: None,
            });
        }
    }

    if item.exists_on_disk {
        let snippets = if let Some(ref bridge) = item.wsl_bridge {
            invoke_wsl_preview(bridge, &item.tool, &item.fs_home, &item.fs_path, 8)
                .unwrap_or_default()
        } else {
            preview_disk_transcript(&item.tool, &item.fs_home, &item.fs_path, 8)
        };
        let note = if snippets.is_empty() {
            Some("No displayable user/assistant text found in the opening records.".to_owned())
        } else {
            None
        };
        return Ok(ItemPreview {
            item_id: item.id.clone(),
            source: "filesystem".to_owned(),
            total_messages: None,
            snippets,
            note,
        });
    }

    Ok(ItemPreview {
        item_id: item.id.clone(),
        source: "none".to_owned(),
        total_messages: Some(0),
        snippets: Vec::new(),
        note: Some("No messages indexed and file is not present on disk.".to_owned()),
    })
}

/// Full-text content search across `history.sqlite` (`chunks_fts`) + local metadata,
/// mapped back to scanned `HistoryItem.id`s with hit counts, reasons, and snippets.
pub fn search_items_content(
    snapshot: &ScanSnapshot,
    query: &str,
    role_filter: &str,
    include_lineage: bool,
    whole_word: bool,
) -> Result<ContentSearchResponse> {
    let started = Instant::now();
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(ContentSearchResponse {
            query: String::new(),
            role: role_filter.to_owned(),
            include_lineage,
            duration_ms: 0,
            db_searched: false,
            total_matched_items: 0,
            hits: Vec::new(),
            warnings: Vec::new(),
        });
    }

    // Map every DB source_key -> scanned item_id.
    let mut item_by_source_key: HashMap<&str, &str> = HashMap::new();
    for (id, item) in &snapshot.items_by_id {
        if let Some(ref db) = item.db {
            item_by_source_key.insert(db.source_key.as_str(), id.as_str());
        }
        for extra in &item.extra_db_source_keys {
            item_by_source_key.insert(extra.as_str(), id.as_str());
        }
    }

    let mut hits_by_item: HashMap<String, SearchItemHit> = HashMap::new();
    let mut warnings = Vec::new();
    let mut db_searched = false;

    if let Some(ref db_path) = snapshot.active_history_db {
        match search_sources_content(db_path, trimmed, role_filter, include_lineage, whole_word) {
            Ok(db_hits) => {
                db_searched = true;
                for h in db_hits {
                    if let Some(&item_id) = item_by_source_key.get(h.source_key.as_str()) {
                        let entry = hits_by_item
                            .entry(item_id.to_owned())
                            .or_insert_with(|| SearchItemHit {
                                item_id: item_id.to_owned(),
                                source_key: Some(h.source_key.clone()),
                                hit_count: 0,
                                user_hit_count: 0,
                                match_reasons: Vec::new(),
                                snippet: None,
                            });
                        entry.hit_count = entry.hit_count.saturating_add(h.hit_count);
                        entry.user_hit_count = entry.user_hit_count.saturating_add(h.user_hit_count);
                        for r in h.match_reasons {
                            if !entry.match_reasons.contains(&r) {
                                entry.match_reasons.push(r);
                            }
                        }
                        if entry.snippet.is_none() {
                            entry.snippet = h.snippet;
                        }
                    }
                }
            }
            Err(err) => warnings.push(format!("Semantic DB content search failed: {err}")),
        }
    } else {
        warnings.push("No history.sqlite loaded; matched path/title/cwd metadata only.".to_owned());
    }

    // Also match disk-only / unindexed items by metadata (`path`, `cwd`, `title`, `native_id`, `managed_session_name`).
    let q_lower = trimmed.to_lowercase();
    let q_words: Vec<&str> = q_lower.split_whitespace().collect();
    for (id, item) in &snapshot.items_by_id {
        if hits_by_item.contains_key(id) {
            continue;
        }
        let hay = format!(
            "{}\n{}\n{}\n{}\n{}",
            item.path,
            item.cwd.as_deref().unwrap_or(""),
            item.title.as_deref().unwrap_or(""),
            item.native_id.as_deref().unwrap_or(""),
            item.managed_session_name.as_deref().unwrap_or("")
        )
        .to_lowercase();
        if q_words.iter().all(|w| hay.contains(w)) {
            hits_by_item.insert(
                id.clone(),
                SearchItemHit {
                    item_id: id.clone(),
                    source_key: item.db.as_ref().map(|d| d.source_key.clone()),
                    hit_count: 0,
                    user_hit_count: 0,
                    match_reasons: vec!["metadata".to_owned()],
                    snippet: None,
                },
            );
        }
    }

    let mut hits: Vec<SearchItemHit> = hits_by_item.into_values().collect();
    hits.sort_by(|a, b| {
        b.user_hit_count
            .cmp(&a.user_hit_count)
            .then_with(|| b.hit_count.cmp(&a.hit_count))
            .then_with(|| a.item_id.cmp(&b.item_id))
    });
    let total_matched_items = hits.len();

    Ok(ContentSearchResponse {
        query: trimmed.to_owned(),
        role: role_filter.to_owned(),
        include_lineage,
        duration_ms: started.elapsed().as_millis() as u64,
        db_searched,
        total_matched_items,
        hits,
        warnings,
    })
}

/// Find all conversations related to an anchor item:
/// 1. Same Outpost session timeline + entire fork tree (parents & descendants).
/// 2. Same working directory (`cwd`).
pub fn find_related_items(snapshot: &ScanSnapshot, item_id: &str) -> Result<RelatedResponse> {
    let anchor = snapshot
        .items_by_id
        .get(item_id)
        .ok_or_else(|| anyhow::anyhow!("Item not found: {item_id}"))?;

    let outpost_session = anchor
        .managed_session_id
        .clone()
        .or_else(|| anchor.db.as_ref().and_then(|d| d.outpost_session.clone()));
    let cwd = anchor
        .cwd
        .clone()
        .or_else(|| anchor.db.as_ref().map(|d| d.cwd.clone()))
        .filter(|s| !s.is_empty());

    // Build fork adjacency graph across all scanned items that have DB source keys.
    let mut item_by_key: HashMap<&str, &str> = HashMap::new();
    let mut parent_of: HashMap<&str, &str> = HashMap::new();
    let mut children_of: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut by_native_id: HashMap<(&str, &str), Vec<&str>> = HashMap::new();

    for (id, item) in &snapshot.items_by_id {
        if let Some(ref db) = item.db {
            item_by_key.insert(db.source_key.as_str(), id.as_str());
            if let Some(ref pid) = db.parent_id {
                parent_of.insert(db.source_key.as_str(), pid.as_str());
                children_of
                    .entry(pid.as_str())
                    .or_default()
                    .push(db.source_key.as_str());
            }
            if !db.native_id.is_empty() {
                by_native_id
                    .entry((db.tool.as_str(), db.native_id.as_str()))
                    .or_default()
                    .push(id.as_str());
            }
        }
    }

    let mut lineage_reasons: HashMap<String, Vec<String>> = HashMap::new();
    let mut add_reason = |id: &str, reason: &str| {
        let entry = lineage_reasons.entry(id.to_owned()).or_default();
        if !entry.iter().any(|r| r == reason) {
            entry.push(reason.to_owned());
        }
    };
    add_reason(item_id, "selected");

    // 1. Outpost session timeline siblings.
    if let Some(ref os) = outpost_session {
        for (id, item) in &snapshot.items_by_id {
            let item_os = item
                .managed_session_id
                .as_deref()
                .or_else(|| item.db.as_ref().and_then(|d| d.outpost_session.as_deref()));
            if item_os == Some(os.as_str()) && id != item_id {
                add_reason(id, "same Outpost session");
            }
        }
    }

    // 2. Fork tree (walk ancestors and descendants via parent_id).
    if let Some(ref db) = anchor.db {
        let mut queue = vec![db.source_key.as_str()];
        let mut visited: HashSet<&str> = [db.source_key.as_str()].into_iter().collect();
        while let Some(cur) = queue.pop() {
            if let Some(&pid) = parent_of.get(cur)
                && visited.insert(pid)
            {
                if let Some(&pid_item) = item_by_key.get(pid) {
                    add_reason(pid_item, "fork lineage");
                }
                queue.push(pid);
            }
            if let Some(kids) = children_of.get(cur) {
                for &kid in kids {
                    if visited.insert(kid) {
                        if let Some(&kid_item) = item_by_key.get(kid) {
                            add_reason(kid_item, "fork lineage");
                        }
                        queue.push(kid);
                    }
                }
            }
        }
        // Also match same native_id (e.g. Claude subagents sharing parent session ID).
        if let Some(sibs) = by_native_id.get(&(db.tool.as_str(), db.native_id.as_str())) {
            for &sib_id in sibs {
                if sib_id != item_id {
                    add_reason(sib_id, "same native session / subagent");
                }
            }
        }
    }

    let mut lineage_and_session: Vec<RelatedItem> = lineage_reasons
        .into_iter()
        .map(|(item_id, reasons)| RelatedItem { item_id, reasons })
        .collect();
    lineage_and_session.sort_by(|a, b| a.item_id.cmp(&b.item_id));

    // 3. Same CWD conversations.
    let mut same_cwd = Vec::new();
    if let Some(ref c) = cwd {
        for (id, item) in &snapshot.items_by_id {
            let item_cwd = item
                .cwd
                .as_deref()
                .or_else(|| item.db.as_ref().map(|d| d.cwd.as_str()));
            if item_cwd == Some(c.as_str()) {
                same_cwd.push(RelatedItem {
                    item_id: id.clone(),
                    reasons: vec![format!("cwd: {c}")],
                });
            }
        }
        same_cwd.sort_by(|a, b| a.item_id.cmp(&b.item_id));
    }

    Ok(RelatedResponse {
        anchor_item_id: item_id.to_owned(),
        outpost_session,
        cwd,
        lineage_and_session,
        same_cwd,
    })
}

/// Dry-run preview of deleting a set of items.
pub fn preview_delete(snapshot: &ScanSnapshot, req: &DeleteRequest) -> Result<DeletePreview> {
    let mut seen_ids = HashSet::new();
    let mut items = Vec::new();
    for id in &req.item_ids {
        if seen_ids.insert(id.as_str())
            && let Some(item) = snapshot.items_by_id.get(id)
        {
            items.push(item);
        }
    }

    let mut files_to_delete: Vec<DeleteFileEntry> = Vec::new();
    let mut seen_files: HashSet<String> = HashSet::new();
    let mut opencode_sessions: Vec<(String, String)> = Vec::new();
    let mut db_source_keys: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut has_disk_kept_while_db_deleted = false;

    for item in &items {
        if req.delete_filesystem && item.exists_on_disk {
            match item.storage_kind {
                StorageKind::File => {
                    if seen_files.insert(item.fs_path.clone()) {
                        files_to_delete.push(DeleteFileEntry {
                            path: item.fs_path.clone(),
                            bytes: item.disk_bytes,
                            is_fallback: false,
                            reason: format!("{} indexed transcript", item.tool_label),
                        });
                    }
                    for fb in &item.fallback_files {
                        let actual = fb.fs_path.as_deref().unwrap_or(&fb.path).to_owned();
                        if seen_files.insert(actual.clone()) {
                            files_to_delete.push(DeleteFileEntry {
                                path: actual,
                                bytes: fb.bytes,
                                is_fallback: true,
                                reason: fb.reason.clone(),
                            });
                        }
                    }
                }
                StorageKind::OpencodeSession => {
                    if let Some(ref nid) = item.native_id {
                        opencode_sessions.push((item.fs_home.clone(), nid.clone()));
                    }
                }
                StorageKind::DbOnly => {}
            }
        } else if !req.delete_filesystem && req.delete_database && item.exists_on_disk {
            has_disk_kept_while_db_deleted = true;
        }

        if req.delete_database {
            if let Some(ref db) = item.db {
                db_source_keys.push(db.source_key.clone());
            }
            for extra in &item.extra_db_source_keys {
                db_source_keys.push(extra.clone());
            }
        }
    }

    if has_disk_kept_while_db_deleted {
        warnings.push(
            "You unchecked 'Delete from filesystem' for on-disk items: if outpost-server is running, it will re-index these files within ~10 seconds."
                .to_owned(),
        );
    }

    let total_disk_bytes: u64 = files_to_delete.iter().map(|f| f.bytes).sum::<u64>()
        + items
            .iter()
            .filter(|i| req.delete_filesystem && i.storage_kind == StorageKind::OpencodeSession)
            .map(|i| i.disk_bytes)
            .sum::<u64>();

    let db_stats = if req.delete_database && !db_source_keys.is_empty() {
        if let Some(ref db_path) = snapshot.active_history_db {
            preview_db_deletion(db_path, &db_source_keys)?
        } else {
            Default::default()
        }
    } else {
        Default::default()
    };

    if req.delete_database
        && !db_source_keys.is_empty()
        && let Some(ref db_path) = snapshot.active_history_db
        && let Some(wal_bytes) = active_drvfs_wal_bytes(db_path)
    {
        let wal_mb = wal_bytes as f64 / (1024.0 * 1024.0);
        warnings.push(format!(
            "Windows Outpost appears to have an active WAL on {} ({wal_mb:.1} MiB). Quit Outpost on Windows before executing a database delete from WSL (or uncheck 'Delete from semantic database' for filesystem-only cleanup).",
            db_path.display()
        ));
    }

    Ok(DeletePreview {
        item_count: items.len(),
        files_to_delete,
        total_disk_bytes,
        opencode_sessions,
        db_sources_to_delete: db_stats.sources,
        db_messages_to_delete: db_stats.messages,
        db_exclusive_documents: db_stats.exclusive_documents,
        db_shared_documents_preserved: db_stats.shared_documents_preserved,
        db_exclusive_chunks: db_stats.exclusive_chunks,
        db_shared_chunks_preserved: db_stats.shared_chunks_preserved,
        db_exclusive_vectors: db_stats.exclusive_vectors,
        db_estimated_reclaim_bytes: db_stats.estimated_reclaim_bytes,
        warnings,
    })
}

/// Execute deletion safely:
/// 1. Preflight DrvFs WAL guard (WSL-only).
/// 2. Delete filesystem files (local or Windows `\\wsl.localhost\...`, strictly confined inside store root) + fallback siblings.
/// 3. Delete OpenCode sessions from `opencode.db` (if any).
/// 4. Delete sources + GC orphans + optional VACUUM in `history.sqlite`.
pub fn execute_delete(snapshot: &ScanSnapshot, req: &DeleteRequest) -> Result<DeleteReport> {
    let mut seen_ids = HashSet::new();
    let mut items = Vec::new();
    for id in &req.item_ids {
        if seen_ids.insert(id.as_str())
            && let Some(item) = snapshot.items_by_id.get(id)
        {
            items.push(item);
        }
    }

    if req.delete_database
        && let Some(ref db_path) = snapshot.active_history_db
        && items.iter().any(|i| i.db.is_some())
        && let Some(wal_bytes) = active_drvfs_wal_bytes(db_path)
    {
        let wal_mb = wal_bytes as f64 / (1024.0 * 1024.0);
        anyhow::bail!(
            "Refusing to modify {} over WSL DrvFs while its Windows WAL is active ({wal_mb:.1} MiB). \
             No files were deleted. Quit Outpost on Windows first (so -wal/-shm closes cleanly), \
             or uncheck 'Delete from semantic database' to clean filesystem files only.",
            db_path.display()
        );
    }

    let mut report = DeleteReport {
        deleted_files: 0,
        deleted_fallback_files: 0,
        pruned_empty_dirs: 0,
        disk_bytes_freed: 0,
        opencode_sessions_deleted: 0,
        db_sources_deleted: 0,
        db_messages_deleted: 0,
        db_documents_deleted: 0,
        db_chunks_deleted: 0,
        db_vectors_deleted: 0,
        db_bytes_before: 0,
        db_bytes_after: 0,
        db_vacuumed: false,
        errors: Vec::new(),
        warnings: Vec::new(),
    };

    let mut opencode_by_db: HashMap<String, Vec<String>> = HashMap::new();
    let mut bridge_batches: HashMap<WslBridgeRef, BridgeDeleteRequest> = HashMap::new();
    let mut db_source_keys: Vec<String> = Vec::new();
    let mut deleted_paths: HashSet<String> = HashSet::new();
    let mut dirs_to_prune: Vec<(PathBuf, PathBuf)> = Vec::new();

    if req.delete_filesystem {
        for item in &items {
            if !item.exists_on_disk {
                continue;
            }
            if let Some(ref bridge) = item.wsl_bridge {
                let batch = bridge_batches
                    .entry(bridge.clone())
                    .or_insert_with(|| BridgeDeleteRequest {
                        state_dir: None,
                        files: Vec::new(),
                        opencode_sessions: Vec::new(),
                        vacuum_opencode: req.vacuum_db,
                    });
                match item.storage_kind {
                    StorageKind::File => {
                        if deleted_paths.insert(item.fs_path.clone()) {
                            batch.files.push(BridgeDeleteFile {
                                home: item.fs_home.clone(),
                                path: item.fs_path.clone(),
                                is_fallback: false,
                            });
                        }
                        for fb in &item.fallback_files {
                            let actual = fb.fs_path.as_deref().unwrap_or(&fb.path).to_owned();
                            if deleted_paths.insert(actual.clone()) {
                                batch.files.push(BridgeDeleteFile {
                                    home: item.fs_home.clone(),
                                    path: actual,
                                    is_fallback: true,
                                });
                            }
                        }
                    }
                    StorageKind::OpencodeSession => {
                        if let Some(ref nid) = item.native_id {
                            batch.opencode_sessions.push(BridgeDeleteOpencode {
                                db_path: item.fs_home.clone(),
                                session_id: nid.clone(),
                            });
                        }
                    }
                    StorageKind::DbOnly => {}
                }
                continue;
            }
            match item.storage_kind {
                StorageKind::File => {
                    let home = PathBuf::from(&item.fs_home);
                    let primary = PathBuf::from(&item.fs_path);
                    if deleted_paths.insert(item.fs_path.clone()) {
                        match delete_confined_file(&home, &primary) {
                            Ok(bytes) => {
                                report.deleted_files += 1;
                                report.disk_bytes_freed =
                                    report.disk_bytes_freed.saturating_add(bytes);
                                if let Some(parent) = primary.parent() {
                                    dirs_to_prune.push((home.clone(), parent.to_path_buf()));
                                }
                            }
                            Err(err) => report.errors.push(format!("{}: {err}", item.fs_path)),
                        }
                    }
                    for fb in &item.fallback_files {
                        let actual = fb.fs_path.as_deref().unwrap_or(&fb.path).to_owned();
                        if deleted_paths.insert(actual.clone()) {
                            let fb_path = PathBuf::from(&actual);
                            match delete_confined_file(&home, &fb_path) {
                                Ok(bytes) => {
                                    report.deleted_fallback_files += 1;
                                    report.disk_bytes_freed =
                                        report.disk_bytes_freed.saturating_add(bytes);
                                }
                                Err(err) => report.errors.push(format!("{actual}: {err}")),
                            }
                        }
                    }
                }
                StorageKind::OpencodeSession => {
                    if let Some(ref nid) = item.native_id {
                        opencode_by_db
                            .entry(item.fs_home.clone())
                            .or_default()
                            .push(nid.clone());
                    }
                }
                StorageKind::DbOnly => {}
            }
        }

        dirs_to_prune.sort_by_key(|a| std::cmp::Reverse(a.1.components().count()));
        let mut seen_dirs = HashSet::new();
        for (home, dir) in dirs_to_prune {
            if !seen_dirs.insert(dir.clone()) {
                continue;
            }
            report.pruned_empty_dirs += prune_empty_ancestors(&home, &dir);
        }

        for (db_str, session_ids) in opencode_by_db {
            match delete_opencode_sessions(Path::new(&db_str), &session_ids, req.vacuum_db) {
                Ok((count, bytes_freed, warn)) => {
                    report.opencode_sessions_deleted += count;
                    report.disk_bytes_freed = report.disk_bytes_freed.saturating_add(bytes_freed);
                    if let Some(w) = warn {
                        report.warnings.push(w);
                    }
                }
                Err(err) => report
                    .errors
                    .push(format!("OpenCode DB {db_str}: {err}")),
            }
        }

        for (bridge, breq) in bridge_batches {
            if breq.files.is_empty() && breq.opencode_sessions.is_empty() {
                continue;
            }
            match invoke_wsl_delete(&bridge, &breq) {
                Ok(res) => {
                    report.deleted_files += res.deleted_files;
                    report.deleted_fallback_files += res.deleted_fallback_files;
                    report.pruned_empty_dirs += res.pruned_empty_dirs;
                    report.disk_bytes_freed =
                        report.disk_bytes_freed.saturating_add(res.disk_bytes_freed);
                    report.opencode_sessions_deleted += res.opencode_sessions_deleted;
                    report.errors.extend(res.errors);
                    report.warnings.extend(res.warnings);
                }
                Err(err) => report.errors.push(format!(
                    "WSL bridge ({}@{}): {err}",
                    bridge.user, bridge.distro
                )),
            }
        }
    }

    if req.delete_database {
        for item in &items {
            if let Some(ref db) = item.db {
                db_source_keys.push(db.source_key.clone());
            }
            for extra in &item.extra_db_source_keys {
                db_source_keys.push(extra.clone());
            }
        }
        if !db_source_keys.is_empty()
            && let Some(ref db_path) = snapshot.active_history_db
        {
            match delete_sources_and_gc(db_path, &db_source_keys, req.vacuum_db) {
                Ok(out) => {
                    report.db_sources_deleted = out.sources_deleted;
                    report.db_messages_deleted = out.messages_deleted;
                    report.db_documents_deleted = out.documents_deleted;
                    report.db_chunks_deleted = out.chunks_deleted;
                    report.db_vectors_deleted = out.vectors_deleted;
                    report.db_bytes_before = out.bytes_before;
                    report.db_bytes_after = out.bytes_after;
                    report.db_vacuumed = out.vacuumed;
                    report.warnings.extend(out.warnings);
                }
                Err(err) => report
                    .errors
                    .push(format!("History DB {}: {err}", db_path.display())),
            }
        }
    }

    Ok(report)
}

pub(crate) fn delete_confined_file(home: &Path, path: &Path) -> Result<u64> {
    if !path.exists() {
        return Ok(0);
    }
    confined(home, path).map_err(|e| anyhow::anyhow!("Refusing unconfined path: {}", e.message))?;
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        anyhow::bail!("Refusing to delete non-regular file or symlink");
    }
    let size = meta.len();
    fs::remove_file(path)?;
    Ok(size)
}

pub(crate) fn prune_empty_ancestors(store_home: &Path, start: &Path) -> usize {
    const PROTECTED_TOP_DIRS: &[&str] = &[
        "projects",
        "sessions",
        "archived_sessions",
        "antigravity-cli",
        "brain",
    ];
    let Ok(real_home) = fs::canonicalize(store_home) else {
        return 0;
    };
    let mut pruned = 0usize;
    let mut cur = start.to_path_buf();
    while let Ok(real_cur) = fs::canonicalize(&cur) {
        if real_cur == real_home || !real_cur.starts_with(&real_home) {
            break;
        }
        if let Some(name) = real_cur.file_name().and_then(|s| s.to_str())
            && PROTECTED_TOP_DIRS.contains(&name)
            && real_cur
                .parent()
                .is_some_and(|p| p == real_home || p.parent() == Some(real_home.as_path()))
        {
            break;
        }
        let is_empty = fs::read_dir(&real_cur)
            .map(|mut rd| rd.next().is_none())
            .unwrap_or(false);
        if !is_empty {
            break;
        }
        if fs::remove_dir(&real_cur).is_err() {
            break;
        }
        pruned += 1;
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent.to_path_buf();
    }
    pruned
}

pub(crate) fn delete_opencode_sessions(
    db_path: &Path,
    session_ids: &[String],
    vacuum: bool,
) -> Result<(usize, u64, Option<String>)> {
    let before = fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);
    let mut conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    let tx = conn.transaction()?;
    let mut deleted = 0usize;
    {
        let mut stmt = tx.prepare("DELETE FROM session WHERE id = ?1")?;
        for sid in session_ids {
            deleted += stmt.execute([sid])?;
        }
    }
    tx.commit()?;
    let mut warning = None;
    if vacuum
        && deleted > 0
        && let Err(err) = conn.execute_batch("VACUUM;")
    {
        warning = Some(format!(
            "Deleted {deleted} OpenCode session(s), but opencode.db VACUUM was skipped ({err})."
        ));
    }
    drop(conn);
    let after = fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);
    Ok((deleted, before.saturating_sub(after), warning))
}

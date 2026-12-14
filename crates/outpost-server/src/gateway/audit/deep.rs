//! Scan one recording, retaining only the requested page of excerpts. The console
//! keeps a count and frame boundary per matching recording for later page jumps.
use super::Journal;
use anyhow::{Result, bail, ensure};
use outpost_protocol::terminal::{Checkpoint, ServerMessage};
use rusqlite::{OpenFlags, params};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, path::Path};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use vte::{Params, Parser, Perform};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::gateway) struct Search {
    text: String,
    #[serde(default)]
    skip: u64,
    limit: usize,
    through: Option<u64>,
}

impl Search {
    pub(in crate::gateway) fn valid(&self) -> bool {
        !self.text.trim().is_empty() && self.text.chars().count() <= 256 && self.limit <= 100
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Hit {
    #[serde(flatten)]
    position: Position,
    before: String,
    matched: String,
    after: String,
}

// An output frame can erase a match later in the same write. A checkpoint
// can scroll it away before the restore finishes. Replay stops at this byte.
#[derive(Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Position {
    seq: u64,
    at_us: u64,
    opening: bool,
    end_byte: usize,
}

#[derive(Serialize)]
pub(in crate::gateway) struct Matches {
    through: u64,
    count: u64,
    hits: Vec<Hit>,
}

const CONTEXT: usize = 48;

// A streaming literal matcher (KMP). Prefix state survives input frames, SGR
// changes, network fragments and database pages, including overlapping hits.
struct Matcher {
    needle: Vec<char>,
    prefix: Vec<usize>,
    matched: usize,
    space: bool,
    history: VecDeque<char>,
    position: Position,
    count: u64,
    skip: u64,
    limit: usize,
    hits: Vec<Hit>,
    trailing: usize,
}

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

impl Matcher {
    fn new(search: &Search) -> Self {
        let needle: Vec<_> = search
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .map(fold)
            .collect();
        let mut prefix = vec![0; needle.len()];
        let mut n = 0;
        for i in 1..needle.len() {
            while n > 0 && needle[i] != needle[n] {
                n = prefix[n - 1];
            }
            if needle[i] == needle[n] {
                n += 1;
            }
            prefix[i] = n;
        }
        Self {
            needle,
            prefix,
            matched: 0,
            space: false,
            history: VecDeque::new(),
            position: Position::default(),
            count: 0,
            skip: search.skip,
            limit: search.limit,
            hits: Vec::new(),
            trailing: 0,
        }
    }

    fn boundary(&mut self) {
        self.matched = 0;
        self.space = false;
        self.history.clear();
        self.trailing = self.hits.len();
    }

    fn feed(&mut self, parser: &mut Parser, bytes: &[u8]) {
        // Only the excerpt page needs exact byte positions for Replay. The
        // rest of the scan uses the parser's bulk UTF-8 path.
        if self.hits.len() < self.limit {
            for (offset, byte) in bytes.iter().enumerate() {
                self.position.end_byte = offset + 1;
                parser.advance(self, std::slice::from_ref(byte));
                if self.hits.len() == self.limit {
                    parser.advance(self, &bytes[offset + 1..]);
                    break;
                }
            }
        } else {
            parser.advance(self, bytes);
        }
    }
}

impl Perform for Matcher {
    fn print(&mut self, c: char) {
        let c = if c.is_whitespace() {
            if self.space {
                return;
            }
            self.space = true;
            ' '
        } else {
            self.space = false;
            c
        };
        for hit in &mut self.hits[self.trailing..] {
            hit.after.push(c);
            if hit.after.len() >= CONTEXT {
                self.trailing += 1;
            }
        }
        if self.hits.len() < self.limit {
            self.history.push_back(c);
            if self.history.len() > self.needle.len() + CONTEXT {
                self.history.pop_front();
            }
        }
        let folded = fold(c);
        while self.matched > 0 && folded != self.needle[self.matched] {
            self.matched = self.prefix[self.matched - 1];
        }
        if folded != self.needle[self.matched] {
            return;
        }
        self.matched += 1;
        if self.matched != self.needle.len() {
            return;
        }
        self.matched = self.prefix[self.matched - 1];
        self.count += 1;
        if self.count > self.skip && self.hits.len() < self.limit {
            let start = self.history.len() - self.needle.len();
            self.hits.push(Hit {
                position: self.position,
                before: self.history.range(..start).collect(),
                matched: self.history.range(start..).collect(),
                after: String::new(),
            });
        }
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\t'..=b'\r' => self.print(' '),
            8 => self.boundary(),
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, _: &Params, _: &[u8], _: bool, action: char) {
        match action {
            'C' | 'a' | 'I' => self.print(' '),
            'A' | 'B' | 'D'..='H' | 'J'..='M' | 'P' | 'S' | 'T' | 'X' | 'd' | 'f' | 'u' => {
                self.boundary()
            }
            _ => {}
        }
    }
}

pub(in crate::gateway) fn scan(
    path: &Path,
    id: Uuid,
    search: Search,
    cancel: &CancellationToken,
) -> Result<Matches> {
    ensure!(search.valid(), "invalid search");
    let db = Journal::open(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let id = id.to_string();
    let (frames, display) = db.conn.query_row(
        "SELECT frame_count, display_bytes FROM gateway_recordings WHERE id=?1",
        [&id],
        |r| Ok((r.get::<_, u64>(0)?, r.get::<_, u64>(1)?)),
    )?;
    let through = search.through.unwrap_or(frames);
    ensure!(through <= frames, "recording changed");
    let mut stmt = db.conn.prepare(
        "SELECT seq,elapsed_us,kind,bytes,data FROM gateway_frames
         WHERE recording=?1 AND seq>?2 AND seq<=?3 ORDER BY seq LIMIT 256",
    )?;
    let mut matcher = Matcher::new(&search);
    let mut parser = Parser::new();
    let mut seq = 0;
    let mut size = 0;
    while seq < through {
        ensure!(!cancel.is_cancelled(), "cancelled");
        let prior = seq;
        let mut batch = Vec::new();
        {
            // Never hold a journal read lock while parsing terminal bytes.
            let mut rows = stmt.query(params![id, seq, through])?;
            let start = size;
            while let Some(row) = rows.next()? {
                ensure!(row.get::<_, u64>(0)? == seq + 1, "missing frame");
                seq += 1;
                let at = row.get::<_, u64>(1)?;
                let kind = row.get_ref(2)?.as_str()?;
                let bytes = row.get::<_, u64>(3)?;
                let data = row.get::<_, Option<Vec<u8>>>(4)?;
                match (kind, data) {
                    ("input", None) => {}
                    ("output" | "screen", Some(data)) if data.len() as u64 == bytes => {
                        size += bytes;
                        batch.push((seq, at, kind == "output", data));
                    }
                    _ => bail!("invalid frame"),
                }
                if size - start >= 512 * 1024 {
                    break;
                }
            }
        }
        ensure!(seq > prior, "missing recording tail");
        for (n, at, output, data) in batch {
            matcher.position = Position {
                seq: n,
                at_us: at,
                opening: !output,
                end_byte: 0,
            };
            if output {
                matcher.feed(&mut parser, &data);
            } else {
                match serde_json::from_slice::<ServerMessage>(&data)? {
                    ServerMessage::Restore {
                        checkpoint: Checkpoint::Data { data, .. },
                    } => matcher.feed(&mut parser, data.as_bytes()),
                    ServerMessage::Restore { .. } | ServerMessage::Clear => {
                        parser = Parser::new();
                        matcher.boundary();
                    }
                    ServerMessage::Ready | ServerMessage::Geometry { .. } => {}
                    _ => bail!("invalid screen update"),
                }
            }
        }
    }
    ensure!(through != frames || size == display, "incomplete recording");
    Ok(Matches {
        through,
        count: matcher.count,
        hits: matcher.hits,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::audit::{provision, test_volume};
    use rusqlite::Connection;

    fn request(text: &str) -> Search {
        Search {
            text: text.into(),
            skip: 0,
            limit: 25,
            through: None,
        }
    }

    #[test]
    fn finds_transient_and_overlapping_output_without_control_payloads() {
        let mut parser = Parser::new();
        let mut m = Matcher::new(&request("aba"));
        m.feed(
            &mut parser,
            b"\x1b]52;c;aba\x07a\x1b[31mBaBa\x1b[0m\r\x1b[2Kgone",
        );
        assert_eq!(m.count, 2);
        assert_eq!(m.hits[0].matched, "aBa");
        assert_eq!(m.hits[1].matched, "aBa");
        assert_eq!(m.hits[1].position.end_byte - m.hits[0].position.end_byte, 2);
        assert!(!m.hits[0].after.contains("gone"));
    }

    #[test]
    fn search_spans_pages_snapshots_and_tracks_byte_positions() -> Result<()> {
        let dir = test_volume();
        let path = provision(dir.path())?;
        let db = Connection::open(&path)?;
        let id = Uuid::new_v4();
        let checkpoint=br#"{"type":"restore","checkpoint":{"phase":"data","buffer":"normal","data":"Start   text"}}"#;
        let out = "Start\x1b[32m 文本".as_bytes();
        let data = b"\x1b[2Kgone";
        let mut frames = vec![("screen", checkpoint.as_slice())];
        frames.extend(vec![("input", &[][..]); 254]);
        frames.push(("output", &out[..out.len() - 1]));
        frames.push(("output", &out[out.len() - 1..]));
        frames.push(("output", data));
        frames.push(("output", out));
        let tx = db.unchecked_transaction()?;
        for (i, (kind, data)) in frames.iter().enumerate() {
            tx.execute(
                "INSERT INTO gateway_frames VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    id.to_string(),
                    i + 1,
                    i,
                    kind,
                    data.len(),
                    (*kind != "input").then_some(data)
                ],
            )?;
        }
        tx.execute(
            "INSERT INTO gateway_recordings(id,target,session,frame_count,display_bytes)
            VALUES (?1,'t','s',?2,?3)",
            params![
                id.to_string(),
                frames.len(),
                checkpoint.len() + 2 * out.len() + data.len()
            ],
        )?;
        tx.commit()?;
        let cancel = CancellationToken::new();
        let find = |s| scan(&path, id, s, &cancel);
        let opening = find(request("start text"))?;
        assert!(opening.hits[0].position.opening);
        assert_eq!(opening.hits[0].position.end_byte, 12);
        let first = find(Search {
            limit: 1,
            ..request("start 文本")
        })?;
        assert_eq!(first.count, 2);
        assert_eq!(first.hits[0].position.seq, 257);
        assert_eq!(first.hits[0].position.end_byte, 1);
        assert_eq!(first.hits[0].matched, "Start 文本");
        assert_eq!(
            find(Search {
                through: Some(258),
                ..request("start 文本")
            })?
            .count,
            1
        );
        let tail = find(Search {
            skip: 1,
            ..request("start 文本")
        })?;
        assert_eq!(tail.hits[0].position.seq, 259);
        assert_eq!(tail.hits[0].position.end_byte, out.len());
        assert_eq!(
            find(Search {
                limit: 0,
                ..request("start 文本")
            })?
            .count,
            2
        );
        db.execute("DELETE FROM gateway_frames WHERE seq=259", [])?;
        assert!(find(request("gone")).is_err());
        cancel.cancel();
        assert!(
            find(Search {
                through: Some(258),
                ..request("gone")
            })
            .is_err()
        );
        Ok(())
    }
}

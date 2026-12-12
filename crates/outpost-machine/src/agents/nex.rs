//! `outpost-terminal agent nex <nex>`: rewrites `session/load` into `session/resume`
//! and replays native Nex JSONL messages (respecting `clear`/`compact`/`undo`) first.

use crate::agents::{relay, ResumeAsLoad};
use crate::error::MachineResult;
use crate::harnesses::nex::{replay_nex_messages, NexHarness};
use crate::harnesses::Harness;
use std::collections::BTreeMap;
use std::path::PathBuf;

pub async fn run_nex_agent(executable: &str) -> MachineResult<i32> {
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let home = PathBuf::from(NexHarness.home(&env, None));
    let hooks = ResumeAsLoad::new(
        move |session_id| replay_nex_messages(&home, session_id),
        "Nex",
    );
    relay(executable, &["acp".into()], hooks).await
}

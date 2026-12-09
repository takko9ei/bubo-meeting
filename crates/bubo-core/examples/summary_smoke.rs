//! Run the same summary service as the desktop app and disclose only metrics.
use std::{io, time::Instant};

use bubo_core::{
    model::{Note, Word},
    store::Store,
    summary::{Codex, SummaryError},
};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct Turn {
    text: String,
    start_ms: u64,
    end_ms: u64,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let turns: Vec<Turn> = serde_json::from_reader(io::stdin().lock())?;
    let directory = tempfile::tempdir()?;
    let mut store = Store::open(":memory:", directory.path())?;
    let meeting = store.create_meeting("公开样本", 0)?;
    let person = store.add_participant(meeting.id, "朗读者", "#536a48", None)?;
    let end = turns.iter().map(|turn| turn.end_ms).max().unwrap_or(0);
    store.replace_transcript(
        meeting.id,
        turns
            .into_iter()
            .map(|turn| Word::new(turn.text, turn.start_ms, turn.end_ms))
            .collect(),
    )?;
    if end > 0 {
        store.correct_segment(meeting.id, 0, end, Some(person.id))?;
    }
    store.replace_notes(
        meeting.id,
        &[Note {
            at_ms: None,
            text: "这是公开英文朗读样本。请概括内容，保留转录引用。".into(),
        }],
    )?;
    let data = store.meeting_data(meeting.id)?;
    let start = Instant::now();
    let result = Codex::default().generate(&data);
    let seconds = start.elapsed().as_secs_f64();
    match result {
        Ok(summary) => {
            let items = summary
                .overview
                .iter()
                .chain(&summary.topics)
                .chain(&summary.viewpoints)
                .chain(&summary.conclusions)
                .chain(summary.actions.iter().map(|action| &action.item))
                .chain(&summary.open_questions);
            let (total, verified, unchecked) =
                items.fold((0, 0, 0), |(total, verified, unchecked), item| {
                    let valid = item
                        .citations
                        .iter()
                        .filter(|citation| citation.verified)
                        .count();
                    (
                        total + item.citations.len(),
                        verified + valid,
                        unchecked
                            + usize::from(
                                item.citations.is_empty() || valid < item.citations.len(),
                            ),
                    )
                });
            let status = if total > 0 && unchecked == 0 {
                "ok"
            } else {
                "warning"
            };
            println!(
                "{}",
                json!({
                    "status": status, "elapsed_s": seconds, "schema_valid": true,
                    "references": { "total": total, "verified": verified, "unverified": total - verified,
                        "items_with_unverified_or_missing_references": unchecked },
                    "sections": {
                        "概要": summary.overview.len(), "议题": summary.topics.len(),
                        "观点": summary.viewpoints.len(), "结论": summary.conclusions.len(),
                        "待办": summary.actions.len(), "未决问题": summary.open_questions.len(),
                    },
                })
            );
        }
        Err(error) => {
            eprintln!("Codex: {error}");
            println!(
                "{}",
                json!({
                    "status": "failed", "elapsed_s": seconds,
                    "schema_valid": (error.kind == SummaryError::InvalidOutput).then_some(false),
                    "reason": error.to_string(),
                })
            );
        }
    }
    Ok(())
}

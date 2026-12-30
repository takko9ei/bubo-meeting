use std::fs;

use bubo_core::{
    export::{ExportFormat, transcript},
    model::{ActionItem, Citation, Note, Summary, SummaryItem, Word},
    store::Store,
};

fn claim(text: &str) -> SummaryItem {
    SummaryItem {
        text: text.into(),
        citations: vec![Citation {
            start_ms: 1250,
            end_ms: 3200,
            verified: true,
            speaker: None,
        }],
        speaker: None,
    }
}

#[test]
fn saved_minutes_survive_reopen_and_export_in_all_three_formats() {
    let root = tempfile::tempdir().unwrap();
    let open = || {
        Store::open(
            root.path().join("meetings.sqlite"),
            root.path().join("audio"),
        )
        .unwrap()
    };
    let mut db = open();
    let id = db.create_meeting("社区周会", 0).unwrap().id;
    db.replace_transcript(
        id,
        vec![Word::new("周五只是候选，来週決めます。", 1250, 3200)],
    )
    .unwrap();
    let person = db.add_participant(id, "小林", "#536a48", Some(1)).unwrap();
    db.correct_segment(id, 1250, 3200, Some(person.id)).unwrap();
    db.replace_notes(
        id,
        &[Note {
            at_ms: Some(2700),
            text: "**手记** 保留原格式".into(),
        }],
    )
    .unwrap();
    let mut overview = claim("日期尚未敲定。");
    overview.citations.push(Citation {
        start_ms: -300,
        end_ms: 0,
        speaker: None,
        verified: false,
    });
    let summary = Summary {
        title: Some("日程 [案]".into()),
        overview: vec![overview],
        topics: vec![claim("会場 *A* & <B>\n# 候选")],
        viewpoints: vec![SummaryItem {
            speaker: Some("小林".into()),
            ..claim("金曜を提案。")
        }],
        conclusions: vec![claim("下周再决定。")],
        actions: vec![ActionItem {
            item: claim("确认会场"),
            owner: Some("小林_1".into()),
            due: Some("来週 [月]".into()),
        }],
        open_questions: vec![claim("是否需要翻译？")],
        ..Summary::default()
    };
    db.set_summary(id, Some(&summary)).unwrap();
    drop(db);

    let mut db = open();
    let data = db.meeting_data(id).unwrap();
    let save = |format: ExportFormat| {
        let path = root.path().join(format!("meeting.{}", format.extension()));
        fs::write(&path, "上一次的文件").unwrap();
        format.save(&data, &path).unwrap();
        fs::read_to_string(path).unwrap()
    };
    let md = save(ExportFormat::Markdown);
    let txt = save(ExportFormat::Txt);
    for (body, prefix) in [(&md, "### "), (&txt, "")] {
        let mut rest = body.as_str();
        for section in ["概要", "议题", "观点", "结论", "后续行动", "未决问题"] {
            rest = rest
                .split_once(&format!("\n{prefix}{section}\n"))
                .unwrap()
                .1;
        }
        assert!(rest.contains("是否需要翻译？"));
        assert!(body.contains("日期尚未敲定。"));
        assert!(
            body.contains("原文 00:00:01.250–00:00:03.200、引用未核实 −00:00:00.300–00:00:00.000")
        );
        assert!(body.contains("小林 · 金曜を提案。"));
        assert!(body.contains("下周再决定。"));
        assert!(body.contains("确认会场"));
        assert!(rest.contains("周五只是候选，来週決めます。"));
        assert!(rest.contains("[00:00:02.700] **手记** 保留原格式"));
        assert!(!body.contains("上一次的文件"));
    }
    assert!(md.starts_with("# 社区周会\n\n## 纪要 · 日程 \\[案\\]"));
    assert!(md.contains(r"会場 \*A\* \& \<B\> \# 候选"));
    assert!(md.contains(r"负责人 小林\_1 · 截止 来週 \[月\]"));
    assert!(txt.contains("会場 *A* & <B> # 候选"));
    assert!(txt.contains("负责人 小林_1 · 截止 来週 [月]"));
    let json: serde_json::Value = serde_json::from_str(&save(ExportFormat::Json)).unwrap();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["summary"], serde_json::json!(data.summary));
    assert_eq!(json["segments"], serde_json::json!(transcript(&data)));
    assert_eq!(db.meeting_data(id).unwrap(), data);
}

#[test]
fn empty_minutes_keep_the_original_layout_and_stale_claims_are_not_reassigned() {
    let root = tempfile::tempdir().unwrap();
    let mut db = Store::open(":memory:", root.path()).unwrap();
    let id = db.create_meeting("周会", 0).unwrap().id;
    for summary in [
        None,
        Some(Summary::default()),
        Some(Summary {
            overview: vec![claim("  ")],
            ..Summary::default()
        }),
    ] {
        db.set_summary(id, summary.as_ref()).unwrap();
        let data = db.meeting_data(id).unwrap();
        assert_eq!(
            ExportFormat::Markdown.render(&data).unwrap(),
            "# 周会\n\n## 转录稿\n\n"
        );
        assert_eq!(
            ExportFormat::Txt.render(&data).unwrap(),
            "周会\n\n转录稿\n\n"
        );
    }
    db.replace_transcript(id, vec![Word::new("候选", 1250, 3200)])
        .unwrap();
    let summary = Summary {
        title: Some("周会".into()),
        viewpoints: vec![SummaryItem {
            speaker: Some("旧姓名".into()),
            ..claim("周五可选")
        }],
        actions: vec![ActionItem {
            item: SummaryItem {
                citations: vec![],
                ..claim("再确认")
            },
            owner: None,
            due: Some("  ".into()),
        }],
        ..Summary::default()
    };
    db.set_summary(id, Some(&summary)).unwrap();
    db.set_summary_failure(id, "模拟失败", Some("仅本地诊断"))
        .unwrap();
    let data = db.meeting_data(id).unwrap();
    for format in [ExportFormat::Markdown, ExportFormat::Txt] {
        let text = format.render(&data).unwrap();
        assert_eq!(text.matches("周会").count(), 1);
        assert!(!text.contains("概要"));
        assert!(text.contains("上次生成的纪要"));
        assert!(!text.contains("模拟失败") && !text.contains("仅本地诊断"));
        assert!(text.contains("纪要记录：旧姓名 · 周五可选"));
        assert!(text.contains("引用未核实 00:00:01.250–00:00:03.200"));
        assert_eq!(text.matches("引用未核实").count(), 2);
        assert!(text.contains("再确认（负责人 未指定 · 截止 未指定）"));
    }
}

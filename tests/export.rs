mod common;

use common::{cfg, open, seg_switch};
use tempfile::tempdir;

use apptime::domain::model::ProcessGroupKind;
use apptime::export::{csv_field, detail_csv, export_csv_files, summary_csv, ExportOptions};
use apptime::storage::ProcessInput;

fn header_of(csv: &str) -> &str {
    csv.lines().next().unwrap_or("")
}

#[test]
fn csv_export_defaults_no_path_no_content_fields() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let store = open(&db_path, &cfg(false, None));

    // 通过 upsert 写入含逗号/引号的显示名，验证 CSV 转义；隐私关闭时 image_path 不落盘。
    store
        .upsert_process(&ProcessInput {
            name: "chrome.exe".to_string(),
            group_kind: ProcessGroupKind::App,
            group_label: Some("Google Chrome".to_string()),
            display_name: "Google, \"Chrome\"".to_string(),
            image_path: Some("C:\\Program Files\\Google\\chrome.exe".to_string()),
            icon_path: None,
            hidden: false,
            seen_at: 100,
        })
        .unwrap();
    store
        .append_segments(&[
            seg_switch("chrome.exe", 100, 10, "2027-01-01"),
            seg_switch("notepad.exe", 110, 5, "2027-01-02"),
        ])
        .unwrap();

    let opts = ExportOptions::default();
    let summary = summary_csv(&store, &opts).unwrap();
    assert_eq!(
        header_of(&summary),
        "day,process_name,display_name,group_kind,group_label,duration_s,session_cnt"
    );
    assert!(
        summary.contains("2027-01-01,chrome.exe,\"Google, \"\"Chrome\"\"\",app,Google Chrome,10,1")
    );
    assert!(summary.contains("2027-01-02,notepad.exe,"));
    assert!(!summary.contains("image_path"));
    assert!(!summary.contains("C:\\Program Files"));

    let detail = detail_csv(&store, &opts).unwrap();
    assert_eq!(
        header_of(&detail),
        "id,day,process_name,started_at,ended_at,started_at_utc,ended_at_utc,duration_s,end_reason"
    );
    assert!(
        detail.contains(",chrome.exe,100,110,1970-01-01T00:01:40Z,1970-01-01T00:01:50Z,10,switch")
    );
    assert!(detail.contains(",notepad.exe,110,115,"));
    assert!(!detail.contains("image_path"));
    assert!(!detail.contains("C:\\Program Files"));

    // 隐私：任何表头/内容都不出现标题、URL、域名、完整路径。
    let combined = format!("{summary}\n{detail}").to_lowercase();
    for forbidden in ["host", "title", "url", "domain", "window_title", "c:\\"] {
        assert!(
            !combined.contains(forbidden),
            "export must not contain '{forbidden}'"
        );
    }

    // 日期范围过滤。
    let opts_day2 = ExportOptions {
        from_day: Some("2027-01-02".to_string()),
        to_day: Some("2027-01-02".to_string()),
    };
    let s2 = summary_csv(&store, &opts_day2).unwrap();
    assert!(s2.contains("notepad.exe"));
    assert!(!s2.contains("chrome.exe"));
    let d2 = detail_csv(&store, &opts_day2).unwrap();
    assert_eq!(d2.lines().count(), 2, "header + 1 row");

    // 写文件。
    let out_dir = dir.path().join("export");
    let result = export_csv_files(&store, &out_dir, &opts).unwrap();
    assert_eq!(result.summary_rows, 2);
    assert_eq!(result.detail_rows, 2);
    assert!(!result.include_process_path);
    assert_eq!(result.summary_path, out_dir.join("summary.csv"));
    assert_eq!(result.detail_path, out_dir.join("sessions.csv"));
    assert!(result.summary_path.exists());
    assert!(result.detail_path.exists());
    assert_eq!(
        std::fs::read_to_string(&result.summary_path).unwrap(),
        summary
    );
    assert_eq!(
        std::fs::read_to_string(&result.detail_path).unwrap(),
        detail
    );
    store.end_run().unwrap();
}

#[test]
fn csv_export_includes_path_only_when_store_process_path_enabled() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let store = open(&db_path, &cfg(true, None));
    let path = "C:\\Program Files\\Google\\chrome.exe";
    store
        .upsert_process(&ProcessInput {
            name: "chrome.exe".to_string(),
            group_kind: ProcessGroupKind::App,
            group_label: Some("Google Chrome".to_string()),
            display_name: "Google Chrome".to_string(),
            image_path: Some(path.to_string()),
            icon_path: None,
            hidden: false,
            seen_at: 100,
        })
        .unwrap();
    store
        .append_segments(&[seg_switch("chrome.exe", 100, 10, "2027-01-01")])
        .unwrap();

    let opts = ExportOptions::default();
    let summary = summary_csv(&store, &opts).unwrap();
    assert_eq!(
        header_of(&summary),
        "day,process_name,display_name,group_kind,group_label,duration_s,session_cnt,image_path"
    );
    assert!(summary.contains("C:\\Program Files\\Google\\chrome.exe"));
    let detail = detail_csv(&store, &opts).unwrap();
    assert!(header_of(&detail).ends_with(",image_path"));
    assert!(detail.contains("C:\\Program Files\\Google\\chrome.exe"));

    let out_dir = dir.path().join("export");
    let result = export_csv_files(&store, &out_dir, &opts).unwrap();
    assert!(result.include_process_path);
    store.end_run().unwrap();
}

#[test]
fn csv_field_escaping() {
    assert_eq!(csv_field("plain"), "plain");
    assert_eq!(csv_field("a,b"), "\"a,b\"");
    assert_eq!(csv_field("a\"b"), "\"a\"\"b\"");
    assert_eq!(csv_field("a\nb"), "\"a\nb\"");
    assert_eq!(csv_field(""), "");
}

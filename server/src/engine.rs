//! Adapter around the external conversion engine CLI.

mod contracts;
mod process;

pub use contracts::{DowngradeRequest, EngineError, INCOMPLETE_MARK, Probe, public_message};
pub(crate) use contracts::looks_like_path;
pub use process::Engine;

#[cfg(test)]
mod tests {
    use super::contracts::{detail, last_line, parse_dropped};
    use super::process::{MAX_PIPE_BYTES, read_bounded, read_capped, take};
    use super::*;
    use crate::model::DropReason;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    #[test]
    fn parse_dropped_ignores_other_and_malformed_lines() {
        let log = concat!(
            "{\"type\":\"run\"}\n",
            "not json\n",
            "{\"type\":\"element_dropped\",\"id\":5,\"class\":\"Wall\",\"reason\":\"cascade\",\"cascade_from\":2,\"rule\":\"x\"}\n",
            "{\"type\":\"element_dropped\",\"id\":\"bad\"}\n",
            "{\"type\":\"field_dropped\",\"class\":\"Wall\"}\n",
            "{\"type\":\"element_dropped\",\"id\":6,\"class\":\"Door\",\"reason\":\"no_rule\",\"cascade_from\":null}\n",
        );
        let d = parse_dropped(log);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].cascade_from, Some(2));
        assert_eq!(d[1].reason, DropReason::NoRule);
    }

    #[test]
    fn public_message_strips_paths_and_data_dir() {
        let data = Path::new("/srv/revit-downgrade data");
        assert_eq!(
            public_message(
                "Cannot open /srv/revit-downgrade data/jobs/ab/in.rvt: denied",
                data
            ),
            "Cannot open [path] denied"
        );
        assert_eq!(
            public_message(
                r"Missing C:\Users\me\x.rfa (link) and 'D:/a/b'",
                Path::new("x")
            ),
            "Missing [path] (link) and [path]"
        );
        assert_eq!(
            public_message(
                "See ~/cache and /tmp/x but keep 2026/2024 and a / b",
                Path::new("")
            ),
            "See [path] and [path] but keep 2026/2024 and a / b"
        );
        assert_eq!(
            public_message("Worksharing central files are not supported yet", data),
            "Worksharing central files are not supported yet"
        );
        assert_eq!(public_message(&"y".repeat(400), data).chars().count(), 300);
    }

    #[tokio::test]
    async fn read_bounded_keeps_the_head_and_drains_the_rest() {
        let data = vec![7u8; 200 * 1024];
        let buf = Arc::new(Mutex::new(Vec::new()));
        read_bounded(Some(&data[..]), buf.clone(), MAX_PIPE_BYTES).await;
        assert_eq!(take(&buf).len(), 64 * 1024);
        read_bounded(None::<&[u8]>, buf.clone(), 10).await;
        assert!(take(&buf).is_empty());
    }

    #[tokio::test]
    async fn read_capped_cuts_at_last_whole_line() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("log.jsonl");
        std::fs::write(&p, b"aaaa\nbbbb\ncccc\n").unwrap();
        assert_eq!(
            read_capped(&p, 100).await.unwrap(),
            (b"aaaa\nbbbb\ncccc\n".to_vec(), false)
        );
        assert_eq!(
            read_capped(&p, 15).await.unwrap(),
            (b"aaaa\nbbbb\ncccc\n".to_vec(), false)
        );
        assert_eq!(
            read_capped(&p, 12).await.unwrap(),
            (b"aaaa\nbbbb\n".to_vec(), true)
        );
        assert!(read_capped(&dir.path().join("none"), 5).await.is_err());
    }

    #[test]
    fn exit_codes_of_errors() {
        assert_eq!(EngineError::Refused("x".into()).exit_code(), Some(3));
        assert_eq!(EngineError::Failed(String::new()).exit_code(), Some(5));
        assert_eq!(
            EngineError::Crashed(Some(9), String::new()).exit_code(),
            Some(9)
        );
        assert_eq!(EngineError::TimedOut.exit_code(), None);
    }

    #[test]
    fn last_line_truncates_and_skips_blank() {
        assert_eq!(last_line(b"a\nb\n\n"), "b");
        assert_eq!(last_line("x".repeat(500).as_bytes()).len(), 300);
    }

    #[test]
    fn detail_keeps_the_last_lines_of_stderr() {
        assert_eq!(detail(b"a\nb\n\nc\n"), "a\nb\nc");
        assert_eq!(detail(b"1\n2\n3\n4\n5\n6\n"), "2\n3\n4\n5\n6");
        let long_then_last = format!("{}\nthe real reason", "x".repeat(1500));
        assert_eq!(detail(long_then_last.as_bytes()), long_then_last);
    }

    #[test]
    fn detail_is_what_the_engine_said() {
        assert_eq!(
            EngineError::Crashed(None, "boom".into())
                .detail()
                .as_deref(),
            Some("boom")
        );
        assert_eq!(EngineError::Failed(String::new()).detail(), None);
        assert_eq!(EngineError::TimedOut.detail(), None);
        assert_eq!(EngineError::Refused("no".into()).detail(), None);
    }
}

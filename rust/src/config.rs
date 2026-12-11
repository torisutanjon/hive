//! owned by HIVE-025
#![allow(dead_code)] // no caller until HIVE-038

pub fn yaml_options() -> serde_saphyr::Options {
    serde_saphyr::options! { strict_booleans: true, no_schema: true }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    struct Settings {
        base_branch: String,
        verify: Vec<String>,
        commit_format: String,
        tracker: String,
        github_repo: String,
    }

    #[derive(Debug, Deserialize)]
    struct TicketKey {
        ticket_key: String,
    }

    fn key(yaml: &str) -> Result<TicketKey, serde_saphyr::Error> {
        serde_saphyr::from_str_with_options(yaml, yaml_options())
    }

    #[test]
    fn yaml_matches_v1() {
        // Front matter split as in v1 src/config.ts.
        let seed = include_str!("../../seed/project.md").replace("\r\n", "\n");
        let front = seed
            .strip_prefix("---\n")
            .and_then(|rest| rest.split_once("\n---\n"))
            .expect("seed front matter")
            .0;
        let s: Settings = serde_saphyr::from_str_with_options(front, yaml_options()).unwrap();
        assert_eq!(s.base_branch, "main");
        assert!(s.verify.is_empty());
        assert_eq!(s.commit_format, "{KEY}-###: {desc}");
        assert_eq!(s.tracker, "hive");
        assert_eq!(s.github_repo, "");

        // SEED-QUOTEDKEY-001
        assert_eq!(key("ticket_key: \"TRUE\"").unwrap().ticket_key, "TRUE");
        for bad in ["TRUE", "NULL", "123"] {
            assert!(key(&format!("ticket_key: {bad}")).is_err(), "{bad}");
        }
    }
}

use std::path::Path;

use super::*;

#[test]
fn g2_manifest_text_parses_and_uuid_is_v4() {
    let id = new_uuid().expect("uuid");
    assert!(config::is_uuid(&id), "{id}");
    assert_eq!(id.chars().nth(14), Some('4'), "{id}");
    let args = InitArgs {
        project_key: "TRUE".into(),
        context_remote: "git@github.com:example/new-context.git".into(),
        branch: "main".into(),
    };
    let text = manifest_text(&id, &args);
    let manifest = config::parse(Path::new(".hive/project.yaml"), &text).expect("manifest");
    assert_eq!(manifest.project_key, "TRUE");
}

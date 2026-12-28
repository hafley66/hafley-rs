use std::path::Path;

/// The environment a spawn test hands its lane. `boop` on its PATH is a stand-in
/// that just stays up: the test is about the tmux session holding it, and the real
/// one is whatever this machine has installed, or nothing at all.
pub(super) fn stamp(root: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let bin = root.join("stub-bin");
    let stub = bin.join("boop");
    std::fs::create_dir_all(&bin).expect("create the stub bin directory");
    std::fs::write(&stub, "#!/bin/sh\nexec sleep 60\n").expect("write the boop stand-in");
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))
        .expect("make the boop stand-in executable");
    let path = std::env::var("PATH").unwrap_or_default();
    boop_store::testing::boop_test_env(root)
        .into_iter()
        .filter(|(key, _)| key != "PATH")
        .chain([("PATH".to_owned(), format!("{}:{path}", bin.display()))])
        .map(|(key, value)| format!("{key}={}", super::shell_quote(&value)))
        .collect::<Vec<_>>()
        .join(" ")
}

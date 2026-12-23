// SPDX-License-Identifier: AGPL-3.0-or-later
const RELEASE: &str = include_str!("../../../.github/workflows/release.yml");

#[test]
fn signed_builds_do_not_share_ci_layers() {
    let ci = include_str!("../../../.github/workflows/ci.yml");
    for key in ["cache-from:", "cache-to:"] {
        assert!(ci.contains(key));
        assert!(!RELEASE.contains(key));
    }
}

#[test]
fn release_classifies_all_hyphenated_tags_as_prereleases() {
    let classify = RELEASE
        .split_once("tag=$GITHUB_REF_NAME")
        .unwrap()
        .1
        .split_once("for name in")
        .unwrap()
        .0;
    for (tag, expected) in [
        ("v1.0.0", "false"),
        ("v1.0.0-dev.1", "true"),
        ("v1.0.0-rc.1", "true"),
    ] {
        let output = std::process::Command::new("bash")
            .env_clear()
            .env("tag", tag)
            .args(["-eu", "-c", &format!("{classify}\necho \"$prerelease\"")])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), expected);
    }
    assert_eq!(RELEASE.matches("--prerelease=\"$prerelease\"").count(), 2);
}

use base64::Engine as _;
use ring::signature::{Ed25519KeyPair, KeyPair as _};

use super::*;

fn v(major: u64, minor: u64, patch: u64) -> Version {
    Version::new(major, minor, patch)
}

fn platform_asset_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "Lumia-Setup-0.1.3-x64.exe"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "Lumia-macos-arm64.dmg"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "Lumia-macos-x64.dmg"
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        "lumia-linux-x64.tar.gz"
    }
}

#[test]
fn parse_changelog_extracts_version_sections() {
    let content =
        "# Changelog\n\npreamble\n\n## v0.1.3\n\n- new feature\n\n## v0.1.2\n\n- initial\n";
    let entries = parse_changelog(content);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].version, v(0, 1, 3));
    assert_eq!(entries[1].version, v(0, 1, 2));
    assert!(entries[0].body.contains("new feature"));
    assert!(entries[1].body.contains("initial"));
}

#[test]
fn parse_changelog_strips_v_prefix_and_handles_no_prefix() {
    let content = "## v0.1.3\nbody1\n## 0.1.2\nbody2\n";
    let entries = parse_changelog(content);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].version, v(0, 1, 3));
    assert_eq!(entries[1].version, v(0, 1, 2));
}

#[test]
fn parse_changelog_ignores_trailing_date_in_header() {
    let content = "## v0.1.3 (2026-07-28)\nbody\n";
    let entries = parse_changelog(content);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].version, v(0, 1, 3));
}

#[test]
fn parse_changelog_handles_separator_between_sections() {
    let content = "## v0.1.3\nbody1\n---\n## v0.1.2\nbody2\n";
    let entries = parse_changelog(content);
    assert_eq!(entries.len(), 2);
    assert!(entries[0].body.contains("body1"));
    assert!(!entries[0].body.contains("body2"));
    assert!(entries[1].body.contains("body2"));
}

#[test]
fn parse_changelog_handles_adjacent_headers() {
    let content = "## v0.1.3\n## v0.1.2\nbody2\n";
    let entries = parse_changelog(content);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].version, v(0, 1, 3));
    assert_eq!(entries[0].body.trim(), "");
    assert_eq!(entries[1].version, v(0, 1, 2));
    assert!(entries[1].body.contains("body2"));
}

#[test]
fn parse_changelog_drops_preamble_before_first_header() {
    let content = "# Changelog\n\n约定：\n- foo\n\n## v0.1.2\nbody\n";
    let entries = parse_changelog(content);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].version, v(0, 1, 2));
}

#[test]
fn parse_changelog_treats_non_version_header_as_body() {
    let content = "## v0.1.3\n## NotAVersion\nstill body\n";
    let entries = parse_changelog(content);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].version, v(0, 1, 3));
    assert!(entries[0].body.contains("NotAVersion"));
    assert!(entries[0].body.contains("still body"));
}

#[test]
fn aggregate_release_notes_filters_and_sorts_descending() {
    let entries = vec![
        ChangelogEntry {
            version: v(0, 1, 2),
            body: "current".into(),
        },
        ChangelogEntry {
            version: v(0, 1, 3),
            body: "minor".into(),
        },
        ChangelogEntry {
            version: v(0, 1, 4),
            body: "latest".into(),
        },
    ];
    let notes = aggregate_release_notes(&entries, &v(0, 1, 2), &v(0, 1, 4), None);
    assert!(notes.contains("## v0.1.4"));
    assert!(notes.contains("## v0.1.3"));
    assert!(!notes.contains("## v0.1.2"));
    let pos4 = notes.find("v0.1.4").unwrap();
    let pos3 = notes.find("v0.1.3").unwrap();
    assert!(pos4 < pos3);
}

#[test]
fn aggregate_release_notes_falls_back_when_no_match() {
    let entries = vec![ChangelogEntry {
        version: v(0, 1, 2),
        body: "current".into(),
    }];
    let notes = aggregate_release_notes(&entries, &v(0, 1, 2), &v(0, 1, 4), Some("fallback notes"));
    assert_eq!(notes, "fallback notes");
}

#[test]
fn aggregate_release_notes_empty_when_no_fallback() {
    let entries: Vec<ChangelogEntry> = vec![];
    let notes = aggregate_release_notes(&entries, &v(0, 1, 2), &v(0, 1, 4), None);
    assert_eq!(notes, "");
}

#[test]
fn aggregate_release_notes_respects_latest_upper_bound() {
    let entries = vec![
        ChangelogEntry {
            version: v(0, 1, 3),
            body: "thirteen".into(),
        },
        ChangelogEntry {
            version: v(0, 1, 4),
            body: "fourteen".into(),
        },
        ChangelogEntry {
            version: v(0, 1, 5),
            body: "fifteen".into(),
        },
    ];
    let notes = aggregate_release_notes(&entries, &v(0, 1, 2), &v(0, 1, 4), None);
    assert!(notes.contains("v0.1.4"));
    assert!(notes.contains("v0.1.3"));
    assert!(!notes.contains("v0.1.5"));
}

#[test]
fn select_asset_picks_the_platform_installer_and_matching_signature() {
    let expected = platform_asset_name();
    let expected_sig = format!("{expected}.sig");
    let sig_url =
        format!("https://github.com/iFence/lumia/releases/download/v0.1.3/{expected_sig}");
    let assets = vec![
        GithubAsset {
            name: "lumia-portable-windows-x64.zip".into(),
            browser_download_url:
                "https://github.com/iFence/lumia/releases/download/v0.1.3/portable.zip".into(),
            size: 100,
        },
        GithubAsset {
            name: expected.into(),
            browser_download_url: format!(
                "https://github.com/iFence/lumia/releases/download/v0.1.3/{expected}"
            ),
            size: 200,
        },
        GithubAsset {
            name: expected_sig,
            browser_download_url: sig_url.clone(),
            size: 89,
        },
        GithubAsset {
            name: "Lumia-Annotation-windows-x64.lumiaplugin".into(),
            browser_download_url: "https://github.com/iFence/lumia/releases/download/v0.1.3/plugin"
                .into(),
            size: 50,
        },
    ];
    let selected = select_asset(&assets).expect("platform asset");
    assert_eq!(selected.name, expected);
    assert_eq!(selected.size, 200);
    assert_eq!(selected.sig_url.as_deref(), Some(sig_url.as_str()));
}

#[test]
fn select_asset_ignores_untrusted_signature_url_and_missing_signature() {
    let expected = platform_asset_name();
    let assets = vec![
        GithubAsset {
            name: expected.into(),
            browser_download_url: format!("https://objects.githubusercontent.com/lumia/{expected}"),
            size: 200,
        },
        GithubAsset {
            name: format!("{expected}.sig"),
            browser_download_url: "https://evil.example.com/fake.sig".into(),
            size: 89,
        },
    ];
    let selected = select_asset(&assets).expect("platform asset");
    assert!(selected.sig_url.is_none());
}

#[test]
fn select_asset_rejects_untrusted_installer_host() {
    let expected = platform_asset_name();
    let assets = vec![GithubAsset {
        name: expected.into(),
        browser_download_url: "https://evil.example.com/installer".into(),
        size: 200,
    }];
    assert!(select_asset(&assets).is_none());
}

#[test]
fn select_asset_returns_none_when_no_match() {
    let assets = vec![GithubAsset {
        name: "Lumia-Annotation-windows-x64.lumiaplugin".into(),
        browser_download_url: "https://github.com/iFence/lumia/releases/download/v0.1.3/p".into(),
        size: 50,
    }];
    assert!(select_asset(&assets).is_none());
}

#[test]
fn validate_asset_name_rejects_path_traversal_and_unsafe_names() {
    assert!(validate_asset_name("Lumia-Setup-0.2.3-x64.exe").is_ok());
    assert!(validate_asset_name("Lumia-macos-arm64.dmg").is_ok());
    assert!(validate_asset_name("lumia-linux-x64.tar.gz").is_ok());

    for bad in [
        "",
        "Lumia-Setup-../../evil-x64.exe",
        "../evil.exe",
        "dir/installer.exe",
        r"dir\installer.exe",
        "C:installer.exe",
        "bad\0name.exe",
        ".hidden.exe",
        "-flag.exe",
        "name\nnewline.exe",
    ] {
        assert!(
            validate_asset_name(bad).is_err(),
            "expected unsafe name {bad:?} to be rejected"
        );
    }
}

#[test]
fn validate_release_url_requires_https_on_trusted_github_hosts() {
    for good in [
        "https://github.com/iFence/lumia/releases/download/v0.2.3/Lumia-Setup-0.2.3-x64.exe",
        "https://objects.githubusercontent.com/github-production-release-asset/foo",
        "https://release-assets.githubusercontent.com/github-production-release-asset/bar",
    ] {
        assert!(
            validate_release_url(good).is_ok(),
            "expected {good} to pass"
        );
    }

    for bad in [
        "http://github.com/iFence/lumia/releases/download/v0.2.3/a.exe",
        "https://evil.example.com/Lumia-Setup-0.2.3-x64.exe",
        "https://github.com.evil.com/Lumia-Setup-0.2.3-x64.exe",
        "https://attacker@github.com/iFence/lumia/releases/download/v0.2.3/a.exe",
        "https://github.com:8443/iFence/lumia/releases/download/v0.2.3/a.exe",
        "file:///tmp/Lumia-Setup-0.2.3-x64.exe",
    ] {
        assert!(
            validate_release_url(bad).is_err(),
            "expected {bad:?} to be rejected"
        );
    }
}

#[test]
fn validate_download_asset_fails_closed_without_signature() {
    let missing_sig = UpdateAsset {
        name: "Lumia-Setup-0.2.3-x64.exe".into(),
        url: "https://github.com/iFence/lumia/releases/download/v0.2.3/Lumia-Setup-0.2.3-x64.exe"
            .into(),
        size: 1024,
        sig_url: None,
    };
    let err = validate_download_asset(&missing_sig).unwrap_err();
    assert!(
        err.to_string()
            .contains("missing cryptographic signature (.sig)"),
        "unexpected error: {err}"
    );

    let traversal = UpdateAsset {
        name: "Lumia-Setup-../../evil-x64.exe".into(),
        url: "https://github.com/iFence/lumia/releases/download/v0.2.3/a.exe".into(),
        size: 1024,
        sig_url: Some("https://github.com/iFence/lumia/releases/download/v0.2.3/a.exe.sig".into()),
    };
    assert!(validate_download_asset(&traversal).is_err());

    let oversized = UpdateAsset {
        name: "Lumia-Setup-0.2.3-x64.exe".into(),
        url: "https://github.com/iFence/lumia/releases/download/v0.2.3/a.exe".into(),
        size: MAX_INSTALLER_DOWNLOAD_BYTES + 1,
        sig_url: Some("https://github.com/iFence/lumia/releases/download/v0.2.3/a.exe.sig".into()),
    };
    assert!(validate_download_asset(&oversized).is_err());
}

#[test]
fn ed25519_installer_signature_verification_accepts_valid_and_rejects_tampered() {
    let key_pair = Ed25519KeyPair::from_seed_unchecked(&[42_u8; 32]).unwrap();
    let other_key_pair = Ed25519KeyPair::from_seed_unchecked(&[99_u8; 32]).unwrap();
    let installer = b"lumia installer payload bytes";
    let sig_b64 = format!(
        "{}\n",
        base64::engine::general_purpose::STANDARD.encode(key_pair.sign(installer).as_ref())
    );

    verify_installer_signature_with_key(key_pair.public_key().as_ref(), installer, &sig_b64)
        .expect("valid signature must verify");

    assert!(verify_installer_signature_with_key(
        key_pair.public_key().as_ref(),
        b"tampered installer payload bytes",
        &sig_b64
    )
    .is_err());

    assert!(verify_installer_signature_with_key(
        other_key_pair.public_key().as_ref(),
        installer,
        &sig_b64
    )
    .is_err());

    assert!(verify_installer_signature_with_key(
        key_pair.public_key().as_ref(),
        installer,
        "not-valid-base64!!!"
    )
    .is_err());

    let mut bad_sig = key_pair.sign(installer).as_ref().to_vec();
    bad_sig[0] ^= 0xff;
    let bad_sig_b64 = base64::engine::general_purpose::STANDARD.encode(bad_sig);
    assert!(verify_installer_signature_with_key(
        key_pair.public_key().as_ref(),
        installer,
        &bad_sig_b64
    )
    .is_err());
}

#[test]
fn private_download_file_uses_unique_private_directory_and_blocks_traversal() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = temp.path().join("updates");

    assert!(create_private_download_file(&root, "Lumia-Setup-../../evil-x64.exe").is_err());

    let (run_dir, dest, mut file) =
        create_private_download_file(&root, "lumia-linux-x64.tar.gz").unwrap();
    file.write_all(b"verified archive").unwrap();
    file.sync_all().unwrap();
    drop(file);

    assert!(run_dir.starts_with(&root));
    assert_eq!(dest.parent(), Some(run_dir.as_path()));
    assert_eq!(
        dest.file_name().and_then(|n| n.to_str()),
        Some("lumia-linux-x64.tar.gz")
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::symlink_metadata(&root)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::symlink_metadata(&run_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::symlink_metadata(&dest)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

#[test]
fn changelog_url_maps_language_to_file() {
    let url = changelog_url(Language::English);
    assert!(url.ends_with("/Changelog.md"), "unexpected: {url}");

    let url = changelog_url(Language::Chinese);
    assert!(url.ends_with("/Changelog-zh-CN.md"), "unexpected: {url}");
}

#[test]
fn update_check_ui_state_helpers() {
    let mut state = UpdateCheckUiState::default();
    assert!(!state.is_busy());
    assert!(!state.has_update());

    state.state = UpdateState::Checking;
    assert!(state.is_busy());

    state.state = UpdateState::Available {
        latest_version: v(0, 2, 0),
        release_notes: "notes".into(),
        asset: UpdateAsset {
            name: "Lumia-Setup-0.2.0-x64.exe".into(),
            url: "https://github.com/iFence/lumia/releases/download/v0.2.0/Lumia-Setup-0.2.0-x64.exe"
                .into(),
            size: 100,
            sig_url: Some(
                "https://github.com/iFence/lumia/releases/download/v0.2.0/Lumia-Setup-0.2.0-x64.exe.sig"
                    .into(),
            ),
        },
    };
    assert!(!state.is_busy());
    assert!(state.has_update());

    state.state = UpdateState::Downloading {
        downloaded_bytes: 50,
        total_bytes: Some(100),
    };
    assert!(state.is_busy());

    state.state = UpdateState::Installing;
    assert!(state.is_busy());

    state.state = UpdateState::UpToDate;
    assert!(!state.is_busy());
    assert!(!state.has_update());

    state.state = UpdateState::Error("err".into());
    assert!(!state.is_busy());
    assert!(!state.has_update());
}

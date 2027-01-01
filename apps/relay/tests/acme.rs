//! Exercise the relay's ACME hook without a network or a Certbot account.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn the_relay_orders_with_one_challenge_and_keeps_the_dns_token_in_its_file() {
    const DNS: &str = "GG_ACME_CLOUDFLARE_CREDENTIALS";
    const WAIT: &str = "GG_ACME_DNS_PROPAGATION_SECONDS";
    const WEB: &str = "GG_ACME_WEBROOT";
    const TOKEN: &str = "example-private-token";
    const STAGING: &str = "https://acme-staging-v02.api.letsencrypt.org/directory";

    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("gg-acme-{id}"));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    // Never fall back to an installed Certbot, even on a noexec temporary volume.
    symlink("/bin/cat", dir.join("cat")).unwrap();
    symlink("/bin/mkdir", dir.join("mkdir")).unwrap();
    let certbot = dir.join("certbot");
    fs::write(
        &certbot,
        r#"#!/bin/sh
set -eu
printf '%s\n' "$@" >args
mkdir -p config/live/gg-relay
echo chain >config/live/gg-relay/fullchain.pem
echo key >config/live/gg-relay/privkey.pem
"#,
    )
    .unwrap();
    fs::set_permissions(certbot, fs::Permissions::from_mode(0o700)).unwrap();
    let mut attempt = 0;
    let mut issue = |settings: &[(&str, &str)], accepted: bool| {
        attempt += 1;
        let state = dir.join(attempt.to_string());
        fs::create_dir(&state).unwrap();
        let out = Command::new(concat!(env!("CARGO_MANIFEST_DIR"), "/renew/issue-acme"))
            .env_clear()
            .env("PATH", &dir)
            .env("STATE_DIRECTORY", &state)
            .env("GG_RENEW_ROLE", "relay")
            .env("GG_RENEW_RELAY_NAME", "relay.test")
            .env("GG_ACME_DIRECTORY", STAGING)
            .env("GG_ACME_ACCOUNT", "test")
            .envs(settings.iter().copied())
            .output()
            .unwrap();
        let args = fs::read_to_string(state.join("args"));
        assert_eq!(out.status.success(), accepted, "{settings:?}: {out:?}");
        assert_eq!(args.is_ok(), accepted, "Certbot for {settings:?}");
        let args = args.unwrap_or_default();
        assert!(!args.contains(TOKEN));
        assert!(!String::from_utf8_lossy(&out.stderr).contains(TOKEN));
        assert_eq!(
            out.stdout,
            if accepted { "chain\nkey\n" } else { "" }.as_bytes()
        );
        args
    };

    issue(&[], false);
    let file = dir.join("private token.ini");
    let path = file.to_str().unwrap();
    fs::write(&file, format!("dns_cloudflare_api_key = {TOKEN}\n")).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    issue(&[(DNS, path)], false);
    fs::write(&file, format!("dns_cloudflare_api_token = {TOKEN}\n")).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    issue(&[(DNS, path)], false);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
    let link = dir.join("link");
    symlink(&file, &link).unwrap();
    issue(&[(DNS, link.to_str().unwrap())], false);
    issue(&[(DNS, "../private token.ini")], false);
    issue(&[(DNS, path), (WEB, "/web")], false);
    issue(&[(DNS, path), (WAIT, "0")], false);
    issue(&[(DNS, path), (WAIT, "181")], false);
    issue(&[(WEB, "/web"), (WAIT, "15")], false);
    issue(
        &[
            (DNS, path),
            ("GG_ACME_DIRECTORY", "https://ca.test/directory"),
            ("GG_ACME_ROOT", "/roots"),
        ],
        false,
    );

    let dns = issue(&[(DNS, path)], true);
    assert!(dns.contains(&format!("--dns-cloudflare-credentials\n{path}\n")));
    assert!(dns.contains("--dns-cloudflare-propagation-seconds\n60\n"));
    assert!(dns.contains("--dns-cloudflare\n"));
    assert!(dns.contains("--preferred-challenges\ndns-01\n"));
    assert!(!dns.contains("--webroot"));
    assert!(dns.contains(&format!("--server\n{STAGING}\n")));
    let custom = issue(&[(DNS, path), (WAIT, "90")], true);
    assert!(custom.contains("--dns-cloudflare-propagation-seconds\n90\n"));
    let web = issue(&[(WEB, "/web")], true);
    assert!(web.contains("--webroot\n--webroot-path\n/web\n"));
    assert!(!web.contains("cloudflare"));
    fs::remove_dir_all(dir).unwrap();
}

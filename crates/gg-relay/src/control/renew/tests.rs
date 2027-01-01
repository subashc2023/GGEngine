use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::Path;

use gg_sha256::digest;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair, date_time_ymd};

use super::*;

#[test]
fn renewal_needs_one_role_a_deadline_and_an_explicit_issuer() {
    let parse = |s: &str| Job::parse(s.split_whitespace().map(OsString::from));
    let job = "--bundle /tls/live --ca /roots --before 7200 --host --issuer /issue";
    assert!(parse(job).unwrap().is_some());
    assert!(parse("--help").unwrap().is_none());
    for bad in [
        format!("{job} --relay-name relay.test"),
        format!("{job} --issuer /other"),
        job.replace("--host", ""),
        job.replace("7200", "0"),
        job.replace("7200", "-5"),
        job.replace("/issue", "issue"),
        job.replace("--issuer /issue", ""),
        job.replace("--ca /roots", ""),
    ] {
        assert!(parse(&bad).is_err());
    }
}

fn script(path: &Path, body: &str) {
    fs::write(
        path,
        format!("#!/bin/sh\nset -eu\ncd \"$(dirname \"$0\")\"\n{body}\n"),
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn only_a_valid_renewal_replaces_the_file_and_confirmation_retries_without_issuing() {
    let id = u64::from_ne_bytes(crate::random().unwrap()[..8].try_into().unwrap());
    let dir = std::env::temp_dir().join(format!("gg-renew-job-{id}"));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let confirm = dir.join("confirm");
    let mut job = Job {
        role: Role::Host,
        bundle: dir.join("live.pem"),
        ca: dir.join("roots.pem"),
        before: 3600,
        issuer: dir.join("issue"),
        confirm: Some(confirm.clone()),
    };
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let root = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
    let leaf = |year| {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec!["relay.test".to_owned()]).unwrap();
        params.not_after = date_time_ymd(year, 1, 1);
        let cert = params.signed_by(&key, &root).unwrap();
        (cert.pem() + &key.serialize_pem(), digest(cert.der()))
    };
    let (expired, _) = leaf(2002);
    let (replacement, fingerprint) = leaf(4096);
    fs::write(&job.bundle, &expired).unwrap();
    fs::set_permissions(&job.bundle, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(dir.join("candidate"), &replacement).unwrap();
    script(&job.issuer, "touch issued\ncat candidate");
    assert!(job.check().is_err());
    assert!(!dir.join("issued").exists());
    fs::write(&job.ca, root.pem()).unwrap();
    script(&job.issuer, "cat candidate\necho PRIVATE >&2\nexit 3");
    assert!(!job.check().unwrap_err().to_string().contains("PRIVATE"));
    assert_eq!(fs::read_to_string(&job.bundle).unwrap(), expired);
    script(
        &job.issuer,
        r#"test "$GG_RENEW_ROLE" = host
test "$GG_RENEW_BEFORE" = 3600
test -z "${GG_RENEW_RELAY_NAME+x}"
test "$GG_RENEW_BUNDLE" -ef live.pem
test "$GG_RENEW_CA" -ef roots.pem
cat candidate"#,
    );
    script(&confirm, "exit 1");
    assert!(job.check().unwrap_err().to_string().contains("confirming"));
    assert_eq!(fs::read_to_string(&job.bundle).unwrap(), replacement);
    let inode = fs::metadata(&job.bundle).unwrap().ino();
    fs::remove_file(&job.issuer).unwrap();
    script(
        &confirm,
        &format!("test \"$1\" = {}\ntouch confirmed", Hex(&fingerprint)),
    );
    job.check().unwrap();
    assert!(dir.join("confirmed").exists());
    assert_eq!(inode, fs::metadata(&job.bundle).unwrap().ino());
    job.role = Role::Relay("relay.test".try_into().unwrap());
    script(
        &confirm,
        r#"test "$GG_RENEW_ROLE" = relay
test "$GG_RENEW_RELAY_NAME" = relay.test
test "$GG_RENEW_BUNDLE" -ef live.pem
test "$GG_RENEW_CA" -ef roots.pem"#,
    );
    job.check().unwrap();
    fs::remove_dir_all(dir).unwrap();
}

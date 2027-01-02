use super::*;
use crate::mcp_remote::{
    AddMcpRemoteRequest, McpRemoteAuthentication, McpRemoteId, McpRemoteVault,
};
use crate::registry::WikiId;
use tempfile::TempDir;

/// A vault whose profiles cover each exclusion, with `hub` appended.
pub(super) fn vault(hub: &str) -> (TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().expect("temporary");
    let paths = VaultPaths::new(temporary.path());
    std::fs::create_dir_all(paths.vulcan_dir()).expect("vulcan dir");
    std::fs::write(
        paths.config_file(),
        format!(
            "[permissions.profiles.agent]\n\
             read = \"all\"\n\
             hub = {{ access = \"post\", topics = \"all\", address = [\"owner\"] }}\n\n\
             [permissions.profiles.loud]\n\
             read = \"all\"\n\
             hub = {{ access = \"post\", topics = \"all\", urgent = true }}\n\n\
             [permissions.profiles.everyone]\n\
             read = \"all\"\n\
             hub = {{ access = \"post\", topics = \"all\", address = \"all\" }}\n\n\
             [permissions.profiles.runner]\n\
             read = \"all\"\n\
             execute = \"allow\"\n\n\
             [permissions.profiles.admin]\n\
             read = \"all\"\n\
             admin_tools = true\n\n\
             {hub}"
        ),
    )
    .expect("config");
    (temporary, paths)
}

pub(super) const OPERATOR_HUB: &str = "[hub]\nenabled = true\n\n\
     [hub.humans.eric]\nme = \"https://eric.example.test/\"\n\n\
     [hub.humans.ana]\n\n\
     [hub.roles]\noperator = [\"human:eric\", \"human:ana\"]\nreviewers = [\"grant:old-agent\"]\n";

pub(super) fn pairing(profiles: &[&str]) -> McpRemotePairing {
    McpRemotePairing {
        enabled: true,
        profiles: profiles.iter().map(|name| (*name).to_string()).collect(),
        max_expiry: None,
    }
}

#[test]
fn profiles_with_wider_authority_are_left_out() {
    let (_temporary, paths) = vault(OPERATOR_HUB);
    let (allowed, excluded) = pairing_profiles(
        &pairing(&["agent", "loud", "everyone", "runner", "admin", "missing"]),
        &paths,
        "unrestricted",
    );
    assert_eq!(allowed, vec!["agent"]);
    let reasons = excluded
        .iter()
        .map(|profile| (profile.name.as_str(), profile.reason.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(reasons[0], ("loud", "it may send urgent posts"));
    assert_eq!(
        reasons[1],
        ("everyone", "it may address everyone (address = \"all\")")
    );
    assert_eq!(reasons[2], ("runner", "it allows host execution"));
    assert_eq!(reasons[3], ("admin", "it lists the admin tools"));
    assert_eq!(reasons[4].0, "missing");
    // Within the ceiling only.
    let (allowed, excluded) = pairing_profiles(&pairing(&["agent"]), &paths, "readonly");
    assert!(allowed.is_empty());
    assert!(excluded[0].reason.contains("ceiling"), "{excluded:?}");
}

#[test]
fn approvers_are_operators_who_can_sign_in_and_role_holders_are_known() {
    let (_temporary, paths) = vault(OPERATOR_HUB);
    let hub = vulcan_core::load_vault_config(&paths).config.hub;
    assert_eq!(approvers(&hub), vec!["eric"]);
    assert!(holds_role(&hub, "old-agent"));
    assert!(holds_role(&hub, "Old-Agent"));
    assert!(!holds_role(&hub, "new-agent"));
    // Lookalikes and other scripts are not paired names.
    assert!(valid_paired_name("gandalf-agent"));
    assert!(!valid_paired_name("gandalf-\u{430}gent"));
    assert!(vulcan_core::valid_hub_name("gandalf-\u{430}gent"));
}

#[test]
fn doctor_names_excluded_profiles_and_a_missing_approver() {
    let (_temporary, paths) = vault("[hub]\nenabled = true\n");
    let wiki = WikiId::parse("notes").expect("wiki");
    let mut remote = AddMcpRemoteRequest {
        id: McpRemoteId::parse("notes").expect("id"),
        bind: "127.0.0.1:8765".to_string(),
        public_url: "https://mcp.example.test/mcp".to_string(),
        authentication: McpRemoteAuthentication::IndieAuth {
            identity: "https://eric.example.test/".to_string(),
        },
        vaults: vec![McpRemoteVault {
            wiki_id: wiki.clone(),
            ceiling_profile: "unrestricted".to_string(),
            default_profile: "readonly".to_string(),
        }],
        redirect_hosts: Vec::new(),
    }
    .into_definition()
    .expect("definition");
    remote.pairing = Some(pairing(&["agent", "loud"]));
    let mut config: DaemonConfig = toml::from_str(&format!(
        "bind = \"127.0.0.1:3210\"\n\n[[vault]]\nid = \"notes\"\npath = {:?}\n",
        paths.vault_root().display().to_string()
    ))
    .expect("daemon config");
    config.mcp_remotes.push(remote);
    let codes = |issues: &[DoctorDiagnosticIssue]| {
        issues
            .iter()
            .filter_map(|issue| issue.code.clone())
            .collect::<Vec<_>>()
    };
    let issues = doctor_issues(&config, &paths);
    assert_eq!(
        codes(&issues),
        vec![
            "pairing-profile-excluded",
            "pairing-no-trusted-proxies",
            "pairing-no-approver"
        ]
    );
    // Listing the proxy, or serving the public host itself, silences it.
    config.mcp_remotes[0].trusted_proxies = vec!["127.0.0.1".parse().unwrap()];
    assert!(
        !codes(&doctor_issues(&config, &paths)).contains(&"pairing-no-trusted-proxies".to_string())
    );
    config.mcp_remotes[0].trusted_proxies.clear();
    assert!(issues[0].message.contains("`loud`"), "{issues:?}");
    // Disabled pairing says nothing.
    config.mcp_remotes[0]
        .pairing
        .as_mut()
        .expect("pairing")
        .enabled = false;
    assert!(doctor_issues(&config, &paths).is_empty());
    // With only excluded profiles, every request would be refused.
    config.mcp_remotes[0].pairing = Some(pairing(&["loud"]));
    assert!(codes(&doctor_issues(&config, &paths)).contains(&"pairing-no-profile".to_string()));
}

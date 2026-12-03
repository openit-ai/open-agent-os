// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! Texts of `editions/company/install.sh`: the dry-run plan (`company_phase_plan`) and the
//! checkpoint notes (`company_phase_notes`: applied, blocked, failed). Generated from the
//! Shell and compared with it by a unit test.

/// `company_phase_plan STAGE`
pub fn plan(stage: &str) -> String {
    match stage {
        "c11" | "c12" | "c13" | "c14" => format!("Integration {stage} plan: require C01-C05 plus the plan dependencies (C11: C06+C07, C12: C06-C08, C13/C14: C06) verified and C02 E host gates, check DB/RLS role, back up E DB, apply the integration adapter migration, select the organization's existing provider or SKIP, configure the organization app and read-only scopes, and store app credentials in the Company EnvironmentFile. Read-back records SKIP for an unselected provider and stays MANUAL until a real external round-trip is recorded. No changes made."),
        "c15" => "C15 plan: require C10 verified and C11-C14 verified or SKIP, close the G11/G12 gates, confirm the single productivity suite, remove SKIP provider keys from the EnvironmentFile and verify they keep no active credential. No changes made.".to_owned(),
        "c09" => "C09 plan: require C01-C03 and C07 verified and C02 E host gates, check DB/RLS role, back up E DB, apply the console migration, install the loopback console service on the existing nginx /company/ path, then read back admin/member tabs, secret masking and service status. No changes made.".to_owned(),
        "c10" => "C10 plan: require C02, C03 and C09 verified and C02 E host gates, check DB/RLS role, back up E DB, apply the console migration through 011, install the console with the HTTPS G10 setup link, keep the console secret and Project API values in the Company EnvironmentFile, then read back the HTTPS G10 link through the local TLS path, the setup/login SQL contract before G10 completes, and a real administrator login with two mappings afterwards. No changes made.".to_owned(),
        "c17" => "C17 plan: require C01, C02, C10 and C15 verified and C16 verified or SKIP and C02 E host gates, check DB/RLS role, back up E DB, apply handover migration 012 and amendment 018, install the daily retention timer and run it once, create a verified backup, restore it and the newest vault key backup into a scratch database, re-run the assistant isolation, audit and ACL search read-backs there and record the measured recovery time (failing above the 4-hour RTO), confirm systemd and reboot survival, require a confirmed external round-trip for each selected integration, and record the handover verdict and member revocation contract. No changes made.".to_owned(),
        "c18" => "C18 plan: require C07 and C10 verified and C02 E host gates, check DB/RLS role, require the single G10 organization and the C10 console unit on a verified oaos-company serve (the governance API lives only there), back up E DB, apply governance migrations 025/026 (amendments of 011), confirm the 0600 governance socket, then print the per-profile token and plugin commands (no token is printed). Read-back: migrations, runtime role boundary, the C18 SQL contract, socket health and no TCP route, then MANUAL until a profile token is issued and a real assistant run consumed an approval decided by a different administrator. No changes made.".to_owned(),
        "c19" => "C19 plan: require C05, C10 and C18 verified and C02 E host gates, check DB/RLS role, require the single G10 organization, the console binary with the profile commands and the Hermes CLI, back up E DB, apply member profile migration 027 (amendment of 011), copy the pinned oaos-governance plugin, provision one Hermes profile per active member (profile, plugin, member-bound token file, gateway.profile_routes) and install the profile sync timer (no token or credential is printed). Read-back: migration, runtime role boundary, the C19 SQL contract, the sync timer and oaos-company profile check, then MANUAL until two member profiles are live and each answered a real assistant turn. No changes made.".to_owned(),
        "c20" => "C20 plan: require C19 verified and C16 verified or SKIP and C02 E host gates, check DB/RLS role, require the single G10 organization, the console binary with oaos-company llm-gateway, the Hermes CLI and OAOS_COMPANY_LLM_<PROVIDER>_BASE_URL for every routed provider, back up E DB if migrations are pending, write the gateway URL to the EnvironmentFile, start the loopback oaos-company-llm.service and point the model provider of every member profile at it (no provider key is written to a profile or printed). Read-back: runtime role boundary, the gateway unit, loopback health, refusal without a profile token, profiles on the gateway and the usage-billing approval boundary, then MANUAL until a member profile made a routed LLM call. No changes made.".to_owned(),
        "c16" => "C16 plan: require C01-C05 and C07 verified and C02 E host gates, check DB/RLS role, back up E DB, apply LLM routing migration, configure the default model and optional G13 premium routes with a standard fallback (usage billing only through a C07 approval decided by a second named administrator), then read back routing, billing approval, cap and owner isolation; G13 not selected records SKIP. No changes made.".to_owned(),
        "c07" => "C07 plan: require C01-C06 verified and C02 E host gates, check DB/RLS role, back up E DB, apply the policy/approval/audit migration, then read back default deny, explicit allow, admin-only one-time JIT approval with expiry and reuse denial, policy version invalidation, and the admin/member audit boundary. No changes made.".to_owned(),
        "c08" => "C08 plan: require C01-C06 verified and C02 E host gates, check DB/RLS role, back up E DB, apply the ACL search migration, then read back personal/shared ACL search, cross-owner denial, ACL change/invalidation/expiry, deletion and audit without content. No changes made.".to_owned(),
        "c06" => "C06 plan: require C01-C05 verified and C02 E host gates, check DB/RLS role, back up E DB, apply the identity isolation migration, then read back owner==credential==provider==output binding, cross-owner and provider denial, revocation and tenant isolation. No changes made.".to_owned(),
        "c05" => "C05 plan: require C01-C04 verified and C02 E host gates, check DB/RLS role and AES-GCM, back up E DB and vault key, apply personal credential migration, then read back owner isolation, rotation and revocation. No changes made.".to_owned(),
        "c04" => "C04 plan: require C01-C03 verified and C02 E host gates, check DB/RLS role, back up E DB, apply assistant migration, then read back two-owner isolation and revocation. No changes made.".to_owned(),
        "c03" => "C03 plan: require C01/C02 verified and C02 E host gates, check DB/RLS role, back up E DB, apply mapping migration, then read back mapping decisions. No changes made.".to_owned(),
        "c02" => "C02 plan: check E isolation, C01 verified, Ubuntu/systemd user manager, backup and rollback paths; create restricted environment and user units; add two nginx TLS paths; test/reload; read back linger, certificate and renewal timer. No changes made.".to_owned(),
        _ => format!("Stage {stage} plan only; no changes made."),
    }
}

/// `company_phase_notes STAGE`: applied, blocked and failed notes.
pub fn notes(stage: &str) -> [String; 3] {
    match stage {
        "c01" => [
            "Migration checksum confirmed; read-back pending".to_owned(),
            "Database prerequisite unavailable".to_owned(),
            "Migration failed; inspect database safely".to_owned(),
        ],
        "c02" => [
            "C02 deployment resources applied; E read-back pending".to_owned(),
            "C02 prerequisite or safety gate pending".to_owned(),
            "C02 deployment failed; inspect rollback snapshot".to_owned(),
        ],
        "c03" => [
            "C03 migration checksum confirmed; E mapping read-back pending".to_owned(),
            "C03 prerequisite, host or database gate pending".to_owned(),
            "C03 migration failed; inspect E backup and schema".to_owned(),
        ],
        "c04" => [
            "C04 migration checksum confirmed; E assistant read-back pending".to_owned(),
            "C04 prerequisite, host or database gate pending".to_owned(),
            "C04 migration failed; inspect E backup and schema".to_owned(),
        ],
        "c05" => [
            "C05 migration checksum and vault key confirmed; E credential read-back pending".to_owned(),
            "C05 prerequisite, host, vault or database gate pending".to_owned(),
            "C05 migration failed; inspect E backup and schema".to_owned(),
        ],
        "c06" => [
            "C06 identity isolation migration checksum confirmed; E read-back pending".to_owned(),
            "C06 prerequisite, host or database gate pending".to_owned(),
            "C06 migration failed; inspect E backup and schema".to_owned(),
        ],
        "c07" => [
            "C07 policy, JIT approval and audit migration checksum confirmed; E read-back pending".to_owned(),
            "C07 prerequisite, host or database gate pending".to_owned(),
            "C07 migration failed; inspect E backup and schema".to_owned(),
        ],
        "c08" => [
            "C08 ACL search migration checksum confirmed; E read-back pending".to_owned(),
            "C08 prerequisite, host or database gate pending".to_owned(),
            "C08 migration failed; inspect E backup and schema".to_owned(),
        ],
        "c09" => [
            "C09 console migration and service confirmed; E read-back pending".to_owned(),
            "C09 prerequisite, host or database gate pending".to_owned(),
            "C09 console migration or service installation failed; inspect E backup and schema".to_owned(),
        ],
        "c10" => [
            "C10 console and G10 setup applied; E read-back pending".to_owned(),
            "C10 prerequisite, Project API, HTTPS origin or database gate pending".to_owned(),
            "C10 migration or console installation failed; inspect E backup and schema".to_owned(),
        ],
        "c11" | "c12" | "c13" | "c14" | "c15" => [
            format!("{stage} applied; E integration read-back pending"),
            format!("{stage} prerequisite, selection or E host gate pending"),
            format!("{stage} adapter configuration failed; inspect E backup and schema"),
        ],
        "c16" => [
            "C16 routing migration and G13 configuration confirmed; E read-back pending".to_owned(),
            "C16 prerequisite, G13 approval, host or database gate pending".to_owned(),
            "C16 migration or routing configuration failed; inspect E backup and schema".to_owned(),
        ],
        "c17" => [
            "C17 backup, recovery, reboot and external evidence applied; E read-back pending".to_owned(),
            "C17 prerequisite, external round-trip, host or database gate pending".to_owned(),
            "C17 migration, backup or recovery drill failed; inspect E backup and schema".to_owned(),
        ],
        "c18" => [
            "C18 governance migrations and API socket confirmed; profile tokens and E read-back pending".to_owned(),
            "C18 prerequisite, console binary, host or database gate pending".to_owned(),
            "C18 migration or governance service check failed; inspect E backup and schema".to_owned(),
        ],
        "c19" => [
            "C19 member profiles provisioned and sync timer enabled; E read-back pending".to_owned(),
            "C19 prerequisite, console binary, Hermes CLI, host or database gate pending".to_owned(),
            "C19 migration, profile provisioning or sync failed; inspect E backup, profiles and schema".to_owned(),
        ],
        "c20" => [
            "C20 LLM gateway running and member profiles pointed at it; E read-back pending".to_owned(),
            "C20 prerequisite, console binary, Hermes CLI, provider URL, host or database gate pending".to_owned(),
            "C20 LLM gateway unit or profile provider update failed; inspect the unit and profiles".to_owned(),
        ],
        _ => [String::new(), String::new(), String::new()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every plan and note is the text of `install.sh` (with `$selected` / `$1` expanded).
    #[test]
    fn texts_match_install_sh() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../editions/company/install.sh"
        );
        let shell = std::fs::read_to_string(path).expect("install.sh");
        let shell = shell.replace("$selected", "STAGE").replace("$1", "STAGE");
        for n in 1..=20 {
            let stage = format!("c{n:02}");
            if stage != "c01" {
                let plan = plan(&stage).replace(&stage, "STAGE");
                assert!(shell.contains(&plan), "plan of {stage}");
            }
            for note in notes(&stage) {
                assert!(!note.is_empty(), "note of {stage}");
                let note = note.replace(&stage, "STAGE");
                assert!(shell.contains(&note), "note of {stage}: {note}");
            }
        }
        assert_eq!(plan("c01"), "Stage c01 plan only; no changes made.");
    }
}

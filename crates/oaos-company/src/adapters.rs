// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! Optional integration adapters (G11/G12, C11-C14, `editions/company/app/integration_adapters.py`,
//! docs/spec/company-service.md §6).
//!
//! An organization activates only the services it already uses. The database
//! (`007_integration_adapters.sql`) is the policy source of truth; this module applies the same
//! contract in the request path: a skipped provider (or one without an organization app) is
//! never called, and a personal delegation never crosses the owner boundary. No credential is
//! stored or echoed here.
//!
//! No service route receives Slack events or OAuth callbacks yet (O3, R3-c); until then only
//! the unit tests use this module.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::{HashMap, HashSet};

use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::Sha256;

pub const SLACK_MAX_SKEW_SECONDS: i64 = 300;
pub const SUITE_GROUP: &str = "productivity";
pub const COLLABORATION_GROUP: &str = "collaboration";

/// `AdapterDenied(reason)`; the reason code carries no secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterDenied(pub &'static str);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Provider {
    pub id: &'static str,
    pub group: &'static str,
    pub org_app: bool,
    pub personal_delegation: bool,
}

pub const PROVIDERS: [Provider; 4] = [
    Provider {
        id: "slack",
        group: COLLABORATION_GROUP,
        org_app: true,
        personal_delegation: false,
    },
    Provider {
        id: "notion",
        group: COLLABORATION_GROUP,
        org_app: true,
        personal_delegation: false,
    },
    Provider {
        id: "google_workspace",
        group: SUITE_GROUP,
        org_app: true,
        personal_delegation: true,
    },
    Provider {
        id: "microsoft_365",
        group: SUITE_GROUP,
        org_app: true,
        personal_delegation: true,
    },
];

pub fn provider(id: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.id == id)
}

/// Read-only scope allowlists; they mirror `company.integration_scope_allowed`.
pub fn read_only_scopes(provider: &str) -> &'static [&'static str] {
    match provider {
        "google_workspace" => &[
            "https://www.googleapis.com/auth/gmail.readonly",
            "https://www.googleapis.com/auth/drive.readonly",
            "https://www.googleapis.com/auth/calendar.readonly",
            "https://www.googleapis.com/auth/documents.readonly",
        ],
        "microsoft_365" => &[
            "Mail.Read",
            "Files.Read",
            "Calendars.Read",
            "User.Read",
            "offline_access",
            "openid",
            "profile",
            "email",
        ],
        _ => &[],
    }
}

pub fn scopes_allowed<S: AsRef<str>>(provider: &str, scopes: &[S]) -> bool {
    let allowed = read_only_scopes(provider);
    !scopes.is_empty() && scopes.iter().all(|s| allowed.contains(&s.as_ref()))
}

/// Organization selection (`provider -> "selected" | "skip"`, default skip) and active apps.
#[derive(Debug, Clone, Default)]
pub struct IntegrationRegistry {
    states: HashMap<String, String>,
    apps: HashSet<String>,
}

impl IntegrationRegistry {
    pub fn new(states: &[(&str, &str)], apps: &[&str]) -> IntegrationRegistry {
        IntegrationRegistry {
            states: states
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            apps: apps.iter().map(|a| (*a).to_owned()).collect(),
        }
    }

    pub fn known(&self, provider_id: &str) -> bool {
        provider(provider_id).is_some()
    }

    pub fn selection(&self, provider_id: &str) -> Result<&str, AdapterDenied> {
        if !self.known(provider_id) {
            return Err(AdapterDenied("unknown_provider"));
        }
        Ok(self.states.get(provider_id).map_or("skip", String::as_str))
    }

    pub fn require_selected(&self, provider_id: &str) -> Result<(), AdapterDenied> {
        if self.selection(provider_id)? != "selected" {
            return Err(AdapterDenied("not_selected"));
        }
        Ok(())
    }

    /// Run `handler` only for a selected provider with an active organization app.
    pub fn dispatch<T>(
        &self,
        provider_id: &str,
        handler: impl FnOnce() -> T,
    ) -> Result<T, AdapterDenied> {
        self.require_selected(provider_id)?;
        if provider(provider_id).is_some_and(|p| p.org_app) && !self.apps.contains(provider_id) {
            return Err(AdapterDenied("app_missing"));
        }
        Ok(handler())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackEvent {
    pub team_id: String,
    pub event_id: String,
    pub user_id: String,
    pub channel_id: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutedEvent {
    pub event: SlackEvent,
    pub member_id: String,
    pub assistant_id: String,
}

/// What `resolve_sender` returns for a registered external account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SenderAccount {
    pub member_id: Option<String>,
    pub active: bool,
}

/// `resolve_sender(team_id, user_id)`.
pub type ResolveSender<'a> = Box<dyn Fn(&str, &str) -> Option<SenderAccount> + 'a>;
/// `lookup_assistant(member_id)`.
pub type LookupAssistant<'a> = Box<dyn Fn(&str) -> Option<String> + 'a>;

pub struct SlackAdapter<'a> {
    registry: &'a IntegrationRegistry,
    resolve_sender: ResolveSender<'a>,
    lookup_assistant: LookupAssistant<'a>,
}

impl<'a> SlackAdapter<'a> {
    pub const NAME: &'static str = "slack";

    pub fn new(
        registry: &'a IntegrationRegistry,
        resolve_sender: impl Fn(&str, &str) -> Option<SenderAccount> + 'a,
        lookup_assistant: impl Fn(&str) -> Option<String> + 'a,
    ) -> SlackAdapter<'a> {
        SlackAdapter {
            registry,
            resolve_sender: Box::new(resolve_sender),
            lookup_assistant: Box::new(lookup_assistant),
        }
    }

    /// `v0=` + HMAC-SHA256(signing secret, `v0:<timestamp>:<body>`).
    pub fn signature(signing_secret: &str, timestamp: &str, body: &[u8]) -> String {
        let Ok(mut mac) = <Hmac<Sha256>>::new_from_slice(signing_secret.as_bytes()) else {
            return String::new();
        };
        mac.update(b"v0:");
        mac.update(timestamp.as_bytes());
        mac.update(b":");
        mac.update(body);
        format!(
            "v0={}",
            crate::service::util::hex(&mac.finalize().into_bytes())
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn verify_event(
        &self,
        signing_secret: &str,
        timestamp: &str,
        signature: Option<&str>,
        body: &[u8],
        now: i64,
        seen_event_ids: &mut HashSet<String>,
        event: SlackEvent,
    ) -> Result<SlackEvent, AdapterDenied> {
        let signature = signature
            .filter(|s| !s.is_empty())
            .ok_or(AdapterDenied("signature_missing"))?;
        let stamp = crate::pystr::int(timestamp).map_err(|_| AdapterDenied("stale_timestamp"))?;
        if now
            .checked_sub(stamp)
            .is_none_or(|skew| skew.abs() > SLACK_MAX_SKEW_SECONDS)
        {
            return Err(AdapterDenied("stale_timestamp"));
        }
        let expected = Self::signature(signing_secret, timestamp, body);
        if !crate::service::util::ct_eq(&expected, signature) {
            return Err(AdapterDenied("signature_mismatch"));
        }
        if !seen_event_ids.insert(event.event_id.clone()) {
            return Err(AdapterDenied("duplicate_event"));
        }
        Ok(event)
    }

    pub fn route(&self, event: SlackEvent) -> Result<RoutedEvent, AdapterDenied> {
        self.registry.require_selected(Self::NAME)?;
        let account = (self.resolve_sender)(&event.team_id, &event.user_id)
            .ok_or(AdapterDenied("unregistered"))?;
        let member_id = account
            .member_id
            .filter(|m| account.active && !m.is_empty())
            .ok_or(AdapterDenied("inactive"))?;
        let assistant_id = (self.lookup_assistant)(&member_id)
            .filter(|a| !a.is_empty())
            .ok_or(AdapterDenied("no_assistant"))?;
        Ok(RoutedEvent {
            event,
            member_id,
            assistant_id,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotionCandidate {
    pub page_id: String,
    pub acl_version: String,
    pub body: String,
}

/// Only explicitly shared pages with a confirmed ACL version are candidates.
pub struct NotionAdapter<'a> {
    registry: &'a IntegrationRegistry,
}

impl<'a> NotionAdapter<'a> {
    pub const NAME: &'static str = "notion";

    pub fn new(registry: &'a IntegrationRegistry) -> NotionAdapter<'a> {
        NotionAdapter { registry }
    }

    pub fn candidate(
        &self,
        shared_page_ids: &[&str],
        page_id: &str,
        acl_version: &str,
        body: &str,
    ) -> Result<NotionCandidate, AdapterDenied> {
        self.registry.require_selected(Self::NAME)?;
        if !shared_page_ids.contains(&page_id) {
            return Err(AdapterDenied("not_shared"));
        }
        if acl_version.is_empty() {
            return Err(AdapterDenied("acl_unconfirmed"));
        }
        Ok(NotionCandidate {
            page_id: page_id.into(),
            acl_version: acl_version.into(),
            body: body.into(),
        })
    }

    pub fn readable(&self, candidate: &NotionCandidate, current_acl_version: Option<&str>) -> bool {
        current_acl_version.is_some_and(|v| v == candidate.acl_version)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delegation {
    pub owner_id: String,
    pub provider: String,
    pub subject_id: String,
    pub scopes: Vec<String>,
    pub active: bool,
}

/// Per-member delegated OAuth for Google Workspace / Microsoft 365.
pub struct SuiteAdapter<'a> {
    pub name: &'static str,
    registry: &'a IntegrationRegistry,
}

impl<'a> SuiteAdapter<'a> {
    /// `ValueError` in Python for a provider without personal delegation.
    pub fn new(registry: &'a IntegrationRegistry, provider_id: &str) -> Option<SuiteAdapter<'a>> {
        let p = provider(provider_id).filter(|p| p.personal_delegation)?;
        Some(SuiteAdapter {
            name: p.id,
            registry,
        })
    }

    pub fn authorize<'d, S: AsRef<str>>(
        &self,
        owner_id: &str,
        delegation: &'d Delegation,
        granted_scopes: &[S],
    ) -> Result<&'d Delegation, AdapterDenied> {
        self.registry.require_selected(self.name)?;
        // An administrator cannot silently read another member's mailbox.
        if delegation.owner_id != owner_id {
            return Err(AdapterDenied("owner_mismatch"));
        }
        if delegation.provider != self.name {
            return Err(AdapterDenied("provider_mismatch"));
        }
        if !delegation.active {
            return Err(AdapterDenied("delegation_unavailable"));
        }
        if !scopes_allowed(self.name, granted_scopes) {
            return Err(AdapterDenied("invalid_scope"));
        }
        if !granted_scopes
            .iter()
            .map(AsRef::as_ref)
            .eq(delegation.scopes.iter().map(String::as_str))
        {
            return Err(AdapterDenied("scope_changed"));
        }
        Ok(delegation)
    }
}

#[cfg(test)]
mod tests {
    //! The assertions of `bootstrap/tests/company-adapters-smoke.sh` (runtime adapters), one to one.
    use super::*;

    fn event(id: &str, user: &str) -> SlackEvent {
        SlackEvent {
            team_id: "T1".into(),
            event_id: id.into(),
            user_id: user.into(),
            channel_id: "C1".into(),
            text: "hello".into(),
        }
    }

    #[test]
    fn adapters_match_smoke() {
        // A skipped provider is never dispatched.
        let registry = IntegrationRegistry::new(&[("slack", "skip")], &["slack"]);
        assert_eq!(
            registry.dispatch("slack", || "called"),
            Err(AdapterDenied("not_selected"))
        );
        // A selected provider without an organization app is refused.
        let registry = IntegrationRegistry::new(&[("slack", "selected")], &[]);
        assert_eq!(
            registry.dispatch("slack", || "called"),
            Err(AdapterDenied("app_missing"))
        );
        assert_eq!(
            registry.dispatch("teams", || "called"),
            Err(AdapterDenied("unknown_provider"))
        );

        // Slack signature, timestamp and replay verification.
        let registry = IntegrationRegistry::new(&[("slack", "selected")], &["slack"]);
        let slack = SlackAdapter::new(
            &registry,
            |team, user| {
                (team == "T1" && user == "U1").then(|| SenderAccount {
                    member_id: Some("m1".into()),
                    active: true,
                })
            },
            |member| (member == "m1").then(|| "a1".to_owned()),
        );
        let body = br#"{"event_id":"Ev1"}"#;
        let stamp = "1700000000";
        let signature = SlackAdapter::signature("topsecret", stamp, body);
        let mut seen = HashSet::new();
        assert!(
            slack
                .verify_event(
                    "topsecret",
                    stamp,
                    Some(&signature),
                    body,
                    1_700_000_000,
                    &mut seen,
                    event("Ev1", "U1")
                )
                .is_ok()
        );
        assert_eq!(
            slack.verify_event(
                "topsecret",
                stamp,
                Some(&signature),
                body,
                1_700_000_000,
                &mut seen,
                event("Ev1", "U1")
            ),
            Err(AdapterDenied("duplicate_event"))
        );
        assert_eq!(
            slack.verify_event(
                "topsecret",
                stamp,
                Some("v0=deadbeef"),
                body,
                1_700_000_000,
                &mut HashSet::new(),
                event("Ev1", "U1")
            ),
            Err(AdapterDenied("signature_mismatch"))
        );
        assert_eq!(
            slack.verify_event(
                "topsecret",
                "1",
                Some(&signature),
                body,
                1_700_000_000,
                &mut HashSet::new(),
                event("Ev1", "U1")
            ),
            Err(AdapterDenied("stale_timestamp"))
        );
        assert_eq!(
            slack.verify_event(
                "topsecret",
                stamp,
                None,
                body,
                1_700_000_000,
                &mut HashSet::new(),
                event("Ev1", "U1")
            ),
            Err(AdapterDenied("signature_missing"))
        );
        let routed = slack.route(event("Ev1", "U1")).expect("routed");
        assert!(routed.member_id == "m1" && routed.assistant_id == "a1");
        assert_eq!(
            slack.route(event("Ev2", "U-unknown")).err(),
            Some(AdapterDenied("unregistered"))
        );

        // Notion only exposes explicitly shared pages with a confirmed ACL version.
        let registry = IntegrationRegistry::new(&[("notion", "selected")], &["notion"]);
        let notion = NotionAdapter::new(&registry);
        let candidate = notion
            .candidate(&["page-1"], "page-1", "acl-v1", "body")
            .expect("candidate");
        assert!(notion.readable(&candidate, Some("acl-v1")));
        assert!(!notion.readable(&candidate, Some("acl-v2")));
        assert!(!notion.readable(&candidate, None));
        assert_eq!(
            notion
                .candidate(&["page-1"], "page-2", "acl-v1", "body")
                .err(),
            Some(AdapterDenied("not_shared"))
        );
        assert_eq!(
            notion.candidate(&["page-1"], "page-1", "", "body").err(),
            Some(AdapterDenied("acl_unconfirmed"))
        );

        // Delegated suite access is read-only and owner-bound.
        assert!(scopes_allowed(
            "google_workspace",
            &["https://www.googleapis.com/auth/gmail.readonly"]
        ));
        assert!(!scopes_allowed(
            "google_workspace",
            &["https://www.googleapis.com/auth/gmail.modify"]
        ));
        assert!(!scopes_allowed("microsoft_365", &["Mail.ReadWrite"]));
        assert!(!scopes_allowed(
            "microsoft_365",
            &["Mail.Read", "Mail.ReadWrite"]
        ));
        let registry =
            IntegrationRegistry::new(&[("google_workspace", "selected")], &["google_workspace"]);
        let suite = SuiteAdapter::new(&registry, "google_workspace").expect("suite");
        let delegation = Delegation {
            owner_id: "owner-a".into(),
            provider: "google_workspace".into(),
            subject_id: "subject-1".into(),
            scopes: vec!["https://www.googleapis.com/auth/gmail.readonly".into()],
            active: true,
        };
        assert!(std::ptr::eq(
            suite
                .authorize("owner-a", &delegation, &delegation.scopes)
                .expect("ok"),
            &delegation
        ));
        assert_eq!(
            suite
                .authorize("owner-b", &delegation, &delegation.scopes)
                .err(),
            Some(AdapterDenied("owner_mismatch"))
        );
        assert_eq!(
            suite
                .authorize(
                    "owner-a",
                    &delegation,
                    &["https://www.googleapis.com/auth/gmail.modify"]
                )
                .err(),
            Some(AdapterDenied("invalid_scope"))
        );
        let revoked = Delegation {
            active: false,
            ..delegation.clone()
        };
        assert_eq!(
            suite
                .authorize("owner-a", &revoked, &delegation.scopes)
                .err(),
            Some(AdapterDenied("delegation_unavailable"))
        );
        assert!(SuiteAdapter::new(&registry, "slack").is_none());
    }

    #[test]
    fn signature_matches_slack_reference() {
        // Python: SlackAdapter.signature('topsecret', '1700000000', b'{"event_id":"Ev1"}')
        let python = "v0=".to_owned()
            + &crate::service::util::hmac_hex(b"topsecret", br#"v0:1700000000:{"event_id":"Ev1"}"#);
        assert_eq!(
            SlackAdapter::signature("topsecret", "1700000000", br#"{"event_id":"Ev1"}"#),
            python
        );
    }
}

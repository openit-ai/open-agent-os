-- oaos-applied-with: 11
-- SPDX-License-Identifier: BUSL-1.1
-- Company edition: see LICENSE-COMPANY at the repository root.
--
-- C18 runtime governance (ADR 0001 §3, §6 R1/R2; docs/spec/company-service.md
-- §11). Applied by C10 and every later phase through the maintenance path as
-- the NOLOGIN Company owner role; the C18 phase gates on it.
--
-- 1. Service tokens. `oaos-company serve` answers the governance API only on
--    its 0600 unix socket and only for a bearer token issued per Hermes
--    profile. PostgreSQL keeps the SHA-256 of the token, never the token.
--    A profile has at most one live token; issuing again revokes the old one.
--    A token may be bound to one member (a personal profile): then only that
--    member may act through it. An unbound token (a shared profile) accepts
--    any active member as the actor and decisions follow that actor.
-- 2. governance_* SECURITY DEFINER functions (db-definers.sql hands them to
--    oaos_company_definer, like console_*): token issue/revoke/list for the
--    `oaos-company governance` command and token + actor authentication for
--    the API. The runtime role cannot read or write the token table directly.
--    After authentication the service sets company.org_id/member_id and every
--    decision runs through the existing invoker functions (authorize_action,
--    request_approval, identity_isolation_decision, llm_route_decision,
--    c07_record_audit) under the C01-C16 row level security.
-- 3. Default tool-action policy bundle (ADR 0001 §3.3): read tools allow,
--    write/external/execution tools approval, administration and credential
--    tools deny. Unknown tools and every MCP tool stay default-deny until an
--    administrator adds a rule (set_policy with a policy.change approval).
--    install_default_policies() installs these rules too; organizations that
--    already installed the C07 bundle receive them here once, with an audit
--    row per rule (the 015 seeding pattern).

-- 1. Token table.
CREATE TABLE company.governance_tokens (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  org_id uuid NOT NULL REFERENCES company.organizations(id),
  profile text NOT NULL CHECK (profile ~ '^[a-z0-9][a-z0-9_-]{0,63}$'),
  member_id uuid,
  token_hash char(64) NOT NULL UNIQUE CHECK (token_hash ~ '^[0-9a-f]{64}$'),
  state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'revoked')),
  issued_at timestamptz NOT NULL DEFAULT now(),
  revoked_at timestamptz,
  last_used_at timestamptz,
  request_id text NOT NULL CHECK (request_id <> ''),
  FOREIGN KEY (org_id, member_id) REFERENCES company.members(org_id, id),
  CHECK ((state = 'revoked') = (revoked_at IS NOT NULL))
);
CREATE UNIQUE INDEX governance_tokens_live_profile
  ON company.governance_tokens(org_id, profile) WHERE state = 'active';
ALTER TABLE company.governance_tokens ENABLE ROW LEVEL SECURITY;
ALTER TABLE company.governance_tokens FORCE ROW LEVEL SECURITY;
CREATE POLICY governance_tokens_definer ON company.governance_tokens
  FOR ALL TO oaos_company_definer USING (true) WITH CHECK (true);
-- Administrators may list their organization's tokens (hashes are not secret
-- material for the API, but the console does not show them either).
CREATE POLICY governance_tokens_admin_read ON company.governance_tokens
  FOR SELECT USING (org_id::text = current_setting('company.org_id', true)
    AND company.c03_admin_ready());
-- 013 default privileges gave the runtime group DML; only the definer
-- functions write tokens.
REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON company.governance_tokens
  FROM oaos_company_runtime, PUBLIC;
GRANT SELECT, INSERT, UPDATE ON company.governance_tokens TO oaos_company_definer;

-- 2. Definer functions.
CREATE FUNCTION company.governance_issue_token(p_org_slug text, p_profile text,
  p_project_user_id text, p_token_hash text)
RETURNS TABLE(decision text, token_id uuid, member_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
DECLARE
  selected_org uuid;
  bound_member uuid;
  created uuid;
BEGIN
  IF p_org_slug IS NULL OR p_org_slug !~ '^[a-z0-9][a-z0-9-]{1,62}$'
     OR p_profile IS NULL OR p_profile !~ '^[a-z0-9][a-z0-9_-]{0,63}$'
     OR p_token_hash IS NULL OR p_token_hash !~ '^[0-9a-f]{64}$' THEN
    RETURN QUERY SELECT 'invalid'::text, NULL::uuid, NULL::uuid; RETURN;
  END IF;
  PERFORM set_config('company.console_bootstrap', 'on', true);
  SELECT o.id INTO selected_org FROM company.organizations o
   WHERE o.slug = p_org_slug AND o.state = 'active';
  IF NOT FOUND THEN
    RETURN QUERY SELECT 'unknown_org'::text, NULL::uuid, NULL::uuid; RETURN;
  END IF;
  PERFORM set_config('company.org_id', selected_org::text, true);
  IF NULLIF(p_project_user_id, '') IS NOT NULL THEN
    SELECT m.id INTO bound_member FROM company.members m
     WHERE m.org_id = selected_org AND m.project_user_id = p_project_user_id
       AND m.state = 'active';
    IF NOT FOUND THEN
      RETURN QUERY SELECT 'unregistered'::text, NULL::uuid, NULL::uuid; RETURN;
    END IF;
  END IF;
  UPDATE company.governance_tokens t SET state = 'revoked', revoked_at = now()
   WHERE t.org_id = selected_org AND t.profile = p_profile AND t.state = 'active';
  INSERT INTO company.governance_tokens(org_id, profile, member_id, token_hash, request_id)
  VALUES (selected_org, p_profile, bound_member, p_token_hash, company.request_id())
  RETURNING id INTO created;
  INSERT INTO company.audit_events(org_id, event_type, action, resource_ref,
    decision, request_id, metadata)
  VALUES (selected_org, 'governance', 'token_issued', p_profile, 'allow',
    company.request_id(), jsonb_build_object('profile', p_profile,
      'bound', bound_member IS NOT NULL));
  RETURN QUERY SELECT 'issued'::text, created, bound_member;
END;
$$;

CREATE FUNCTION company.governance_revoke_token(p_org_slug text, p_profile text)
RETURNS TABLE(decision text, revoked integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
DECLARE
  selected_org uuid;
  count_revoked integer;
BEGIN
  IF p_org_slug IS NULL OR p_org_slug !~ '^[a-z0-9][a-z0-9-]{1,62}$'
     OR p_profile IS NULL OR p_profile !~ '^[a-z0-9][a-z0-9_-]{0,63}$' THEN
    RETURN QUERY SELECT 'invalid'::text, 0; RETURN;
  END IF;
  PERFORM set_config('company.console_bootstrap', 'on', true);
  SELECT o.id INTO selected_org FROM company.organizations o WHERE o.slug = p_org_slug;
  IF NOT FOUND THEN
    RETURN QUERY SELECT 'unknown_org'::text, 0; RETURN;
  END IF;
  PERFORM set_config('company.org_id', selected_org::text, true);
  UPDATE company.governance_tokens t SET state = 'revoked', revoked_at = now()
   WHERE t.org_id = selected_org AND t.profile = p_profile AND t.state = 'active';
  GET DIAGNOSTICS count_revoked = ROW_COUNT;
  IF count_revoked = 0 THEN
    RETURN QUERY SELECT 'not_found'::text, 0; RETURN;
  END IF;
  INSERT INTO company.audit_events(org_id, event_type, action, resource_ref,
    decision, request_id, metadata)
  VALUES (selected_org, 'governance', 'token_revoked', p_profile, 'allow',
    company.request_id(), jsonb_build_object('profile', p_profile));
  RETURN QUERY SELECT 'revoked'::text, count_revoked;
END;
$$;

CREATE FUNCTION company.governance_list_tokens(p_org_slug text)
RETURNS TABLE(profile text, project_user_id text, state text, issued_at timestamptz,
  revoked_at timestamptz, last_used_at timestamptz)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
DECLARE selected_org uuid;
BEGIN
  PERFORM set_config('company.console_bootstrap', 'on', true);
  SELECT o.id INTO selected_org FROM company.organizations o WHERE o.slug = p_org_slug;
  IF NOT FOUND THEN RETURN; END IF;
  PERFORM set_config('company.org_id', selected_org::text, true);
  RETURN QUERY SELECT t.profile, m.project_user_id, t.state, t.issued_at,
      t.revoked_at, t.last_used_at
    FROM company.governance_tokens t
    LEFT JOIN company.members m ON m.org_id = t.org_id AND m.id = t.member_id
   WHERE t.org_id = selected_org
   ORDER BY t.profile, t.issued_at;
END;
$$;

-- Token + actor. Unknown, revoked and profile-mismatched tokens are the same
-- 'invalid_token' (no existence oracle). The actor is the Hermes ACTOR (the
-- Project user ID of whoever sent the turn); it must be an active member of
-- the token's organization and, for a member-bound token, that member.
CREATE FUNCTION company.governance_authenticate(p_token_hash text, p_profile text,
  p_actor text)
RETURNS TABLE(decision text, org_id uuid, member_id uuid, role text)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
DECLARE
  token company.governance_tokens%ROWTYPE;
  actor company.members%ROWTYPE;
BEGIN
  IF p_token_hash IS NULL OR p_token_hash !~ '^[0-9a-f]{64}$'
     OR p_profile IS NULL OR p_profile !~ '^[a-z0-9][a-z0-9_-]{0,63}$'
     OR p_actor IS NULL OR p_actor !~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$' THEN
    RETURN QUERY SELECT 'invalid'::text, NULL::uuid, NULL::uuid, NULL::text; RETURN;
  END IF;
  SELECT t.* INTO token FROM company.governance_tokens t
   WHERE t.token_hash = p_token_hash AND t.state = 'active';
  IF NOT FOUND OR token.profile <> p_profile THEN
    RETURN QUERY SELECT 'invalid_token'::text, NULL::uuid, NULL::uuid, NULL::text; RETURN;
  END IF;
  PERFORM set_config('company.console_bootstrap', 'on', true);
  PERFORM set_config('company.org_id', token.org_id::text, true);
  IF NOT EXISTS (SELECT 1 FROM company.organizations o
                  WHERE o.id = token.org_id AND o.state = 'active') THEN
    RETURN QUERY SELECT 'invalid_token'::text, NULL::uuid, NULL::uuid, NULL::text; RETURN;
  END IF;
  SELECT m.* INTO actor FROM company.members m
   WHERE m.org_id = token.org_id AND m.project_user_id = p_actor AND m.state = 'active';
  IF NOT FOUND THEN
    INSERT INTO company.audit_events(org_id, event_type, action, resource_ref,
      decision, reason_code, request_id, metadata)
    VALUES (token.org_id, 'governance', 'actor_denied', token.profile, 'deny',
      'unregistered_actor', company.request_id(),
      jsonb_build_object('profile', token.profile));
    RETURN QUERY SELECT 'unregistered_actor'::text, NULL::uuid, NULL::uuid, NULL::text;
    RETURN;
  END IF;
  IF token.member_id IS NOT NULL AND token.member_id <> actor.id THEN
    INSERT INTO company.audit_events(org_id, actor_id, event_type, action, resource_ref,
      decision, reason_code, request_id, metadata)
    VALUES (token.org_id, actor.id, 'governance', 'actor_denied', token.profile, 'deny',
      'profile_owner_mismatch', company.request_id(),
      jsonb_build_object('profile', token.profile));
    RETURN QUERY SELECT 'actor_mismatch'::text, NULL::uuid, NULL::uuid, NULL::text;
    RETURN;
  END IF;
  UPDATE company.governance_tokens t SET last_used_at = now() WHERE t.id = token.id;
  RETURN QUERY SELECT 'allow'::text, token.org_id, actor.id, actor.role;
END;
$$;

REVOKE ALL ON FUNCTION company.governance_issue_token(text, text, text, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION company.governance_revoke_token(text, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION company.governance_list_tokens(text) FROM PUBLIC;
REVOKE ALL ON FUNCTION company.governance_authenticate(text, text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION company.governance_issue_token(text, text, text, text)
  TO oaos_company_runtime;
GRANT EXECUTE ON FUNCTION company.governance_revoke_token(text, text) TO oaos_company_runtime;
GRANT EXECUTE ON FUNCTION company.governance_list_tokens(text) TO oaos_company_runtime;
GRANT EXECUTE ON FUNCTION company.governance_authenticate(text, text, text)
  TO oaos_company_runtime;

-- 2b. Decisions after authentication. SECURITY INVOKER: they run as the
--     runtime role under the session member the service set from
--     governance_authenticate, so every C04-C07 row level policy, trigger and
--     audit rule applies unchanged.
--
-- An approval request is bound to (action, resource digest, context digest).
-- The plugin sends the digest of the normalised tool arguments; the service
-- derives the context digest from the profile and target. A retry of the same
-- call therefore finds its own request: a pending one is reported again
-- (no duplicate request), an approved one is consumed once by
-- authorize_action. Optional identity arguments run the C06
-- owner == credential == provider == output check first.
CREATE FUNCTION company.governance_authorize(p_action text, p_resource_digest text,
  p_context_digest text, p_approval_id uuid DEFAULT NULL,
  p_assistant uuid DEFAULT NULL, p_secret uuid DEFAULT NULL,
  p_provider text DEFAULT NULL, p_output uuid DEFAULT NULL)
RETURNS TABLE(decision text, reason_code text, policy_version integer,
  approval_id uuid, expires_at timestamptz)
LANGUAGE plpgsql VOLATILE SECURITY INVOKER AS $$
DECLARE
  existing company.approvals%ROWTYPE;
  gate record;
  created record;
  chosen uuid := p_approval_id;
BEGIN
  IF NOT company.c04_member_ready() THEN
    RETURN QUERY SELECT 'deny'::text, 'unauthenticated'::text, 0, NULL::uuid,
      NULL::timestamptz;
    RETURN;
  END IF;
  IF p_assistant IS NOT NULL OR p_secret IS NOT NULL OR p_provider IS NOT NULL
     OR p_output IS NOT NULL THEN
    IF company.identity_isolation_decision(p_assistant, p_secret, p_provider, p_output)
         IS DISTINCT FROM 'allow' THEN
      PERFORM company.c07_record_audit('execution', 'action_denied', p_action,
        'deny', 'identity_denied', NULL, jsonb_build_object('action', p_action));
      RETURN QUERY SELECT 'deny'::text, 'identity_denied'::text, 0, NULL::uuid,
        NULL::timestamptz;
      RETURN;
    END IF;
  END IF;
  IF chosen IS NULL THEN
    SELECT a.* INTO existing FROM company.approvals a
     WHERE a.org_id::text = current_setting('company.org_id', true)
       AND a.requester_id::text = current_setting('company.member_id', true)
       AND a.action = p_action AND a.resource_digest = p_resource_digest
       AND a.context_digest = p_context_digest
       AND a.state IN ('pending', 'approved') AND a.expires_at > now()
     ORDER BY (a.state = 'approved') DESC, a.expires_at DESC
     LIMIT 1;
    IF FOUND AND existing.state = 'approved' THEN
      chosen := existing.id;
    END IF;
  END IF;
  SELECT g.* INTO gate
    FROM company.authorize_action(p_action, p_resource_digest, p_context_digest, chosen) g;
  IF gate.decision = 'deny' AND gate.reason_code = 'approval_required' THEN
    IF existing.id IS NOT NULL AND existing.state = 'pending' THEN
      RETURN QUERY SELECT 'pending'::text, 'approval_pending'::text, gate.policy_version,
        existing.id, existing.expires_at;
      RETURN;
    END IF;
    SELECT r.* INTO created
      FROM company.request_approval(p_action, p_resource_digest, p_context_digest) r;
    IF created.decision = 'created' THEN
      RETURN QUERY SELECT 'pending'::text, 'approval_requested'::text, gate.policy_version,
        created.approval_id, created.expires_at;
      RETURN;
    END IF;
    RETURN QUERY SELECT 'deny'::text, COALESCE(created.decision, 'approval_unavailable'),
      gate.policy_version, NULL::uuid, NULL::timestamptz;
    RETURN;
  END IF;
  IF gate.decision = 'deny' AND gate.reason_code = 'approval_pending' THEN
    SELECT a.* INTO existing FROM company.approvals a WHERE a.id = gate.approval_id;
    IF existing.expires_at <= now() THEN
      -- authorize_action reports a still-pending row before its expiry check.
      RETURN QUERY SELECT 'deny'::text, 'expired'::text, gate.policy_version,
        gate.approval_id, existing.expires_at;
      RETURN;
    END IF;
    RETURN QUERY SELECT 'pending'::text, 'approval_pending'::text, gate.policy_version,
      gate.approval_id, existing.expires_at;
    RETURN;
  END IF;
  RETURN QUERY SELECT gate.decision, gate.reason_code, gate.policy_version,
    gate.approval_id, NULL::timestamptz;
END;
$$;

-- POST /approvals: an explicit JIT request for an approval-gated action, or
-- the caller's live request for the same binding.
CREATE FUNCTION company.governance_request_approval(p_action text,
  p_resource_digest text, p_context_digest text)
RETURNS TABLE(decision text, approval_id uuid, state text, expires_at timestamptz)
LANGUAGE plpgsql VOLATILE SECURITY INVOKER AS $$
DECLARE
  existing company.approvals%ROWTYPE;
  created record;
BEGIN
  IF NOT company.c04_member_ready() THEN
    RETURN QUERY SELECT 'denied'::text, NULL::uuid, NULL::text, NULL::timestamptz;
    RETURN;
  END IF;
  SELECT a.* INTO existing FROM company.approvals a
   WHERE a.org_id::text = current_setting('company.org_id', true)
     AND a.requester_id::text = current_setting('company.member_id', true)
     AND a.action = p_action AND a.resource_digest = p_resource_digest
     AND a.context_digest = p_context_digest
     AND a.state IN ('pending', 'approved') AND a.expires_at > now()
   ORDER BY (a.state = 'approved') DESC, a.expires_at DESC
   LIMIT 1;
  IF FOUND THEN
    RETURN QUERY SELECT 'existing'::text, existing.id, existing.state, existing.expires_at;
    RETURN;
  END IF;
  SELECT r.* INTO created
    FROM company.request_approval(p_action, p_resource_digest, p_context_digest) r;
  IF created.decision = 'created' THEN
    RETURN QUERY SELECT 'created'::text, created.approval_id, 'pending'::text,
      created.expires_at;
    RETURN;
  END IF;
  RETURN QUERY SELECT created.decision, NULL::uuid, NULL::text, NULL::timestamptz;
END;
$$;

-- 3. Tool-action default bundle. Action names are what the oaos-governance
--    plugin sends: tool.<toolset>.<tool> for Hermes built-in tools (toolset
--    from the Hermes tool registry), mcp.<server>.<tool> for MCP tools.
CREATE FUNCTION company.tool_policy_seeds()
RETURNS TABLE(action text, risk text, decision text)
LANGUAGE sql IMMUTABLE AS $$
  SELECT s.action, s.risk, s.decision FROM (VALUES
    -- read: allow
    ('tool.file.read_file', 'low', 'allow'),
    ('tool.file.search_files', 'low', 'allow'),
    ('tool.web.web_search', 'low', 'allow'),
    ('tool.web.web_extract', 'low', 'allow'),
    ('tool.session_search.session_search', 'low', 'allow'),
    ('tool.skills.skills_list', 'low', 'allow'),
    ('tool.skills.skill_view', 'low', 'allow'),
    ('tool.todo.todo_list', 'low', 'allow'),
    ('tool.clarify.clarify', 'low', 'allow'),
    ('tool.vision.vision_analyze', 'low', 'allow'),
    -- write, external send, execution: approval
    ('tool.file.write_file', 'high', 'approval'),
    ('tool.file.patch', 'high', 'approval'),
    ('tool.terminal.terminal', 'high', 'approval'),
    ('tool.terminal.process_manage', 'high', 'approval'),
    ('tool.code_execution.execute_code', 'high', 'approval'),
    ('tool.delegation.delegate_task', 'high', 'approval'),
    ('tool.memory.memory', 'medium', 'approval'),
    ('tool.skills.skill_manage', 'high', 'approval'),
    ('tool.browser-cdp.browser_cdp', 'high', 'approval'),
    ('tool.browser-use.browser_exec', 'high', 'approval'),
    ('tool.computer_use.computer_use', 'high', 'approval'),
    ('tool.image_gen.image_generate', 'medium', 'approval'),
    ('tool.tts.text_to_speech', 'medium', 'approval'),
    -- administration, credentials, unattended runs: deny
    ('tool.browser.browser_vault', 'high', 'deny'),
    ('tool.connections.manage_connections', 'high', 'deny'),
    ('tool.catalog.manage_catalog', 'high', 'deny'),
    ('tool.discord_admin.discord_admin', 'high', 'deny'),
    ('tool.cronjob.cronjob_manage', 'high', 'deny')
  ) AS s(action, risk, decision);
$$;

-- C07 bundle plus the tool rules; policy.change stays last so the bundle
-- itself needs no approval (015 contract). Returns the number of rules set.
CREATE OR REPLACE FUNCTION company.install_default_policies()
RETURNS TABLE(decision text, policy_count integer)
LANGUAGE plpgsql VOLATILE SECURITY INVOKER AS $$
DECLARE seeds text[][] := ARRAY[
    ['self.chat', 'low', 'allow'],
    ['knowledge.read', 'low', 'allow'],
    ['mail.send', 'high', 'approval'],
    ['document.modify', 'high', 'approval'],
    ['external.send', 'high', 'approval'],
    ['llm.billing.usage', 'high', 'approval'],
    ['unattended.run', 'high', 'deny'],
    ['tool.unregistered', 'high', 'deny']];
DECLARE i integer;
DECLARE seed record;
DECLARE total integer := 0;
BEGIN
  IF NOT company.c03_admin_ready() THEN
    RETURN QUERY SELECT 'denied'::text, NULL::integer; RETURN;
  END IF;
  IF EXISTS (SELECT 1 FROM company.policies p
              WHERE p.org_id::text = current_setting('company.org_id', true)
                AND p.action = 'policy.change') THEN
    RETURN QUERY SELECT 'already_installed'::text,
      (SELECT count(*)::integer FROM company.policies p
        WHERE p.org_id::text = current_setting('company.org_id', true));
    RETURN;
  END IF;
  FOR i IN 1 .. array_length(seeds, 1) LOOP
    PERFORM company.set_policy(seeds[i][1], seeds[i][2], seeds[i][3]);
    total := total + 1;
  END LOOP;
  FOR seed IN SELECT * FROM company.tool_policy_seeds() LOOP
    PERFORM company.set_policy(seed.action, seed.risk, seed.decision);
    total := total + 1;
  END LOOP;
  PERFORM company.set_policy('policy.change', 'high', 'approval');
  total := total + 1;
  RETURN QUERY SELECT 'installed'::text, total;
END;
$$;

-- Organizations that installed the C07 bundle before this migration receive
-- the tool rules once (owner path, this transaction only). The change guard
-- would require a policy.change approval per rule, so it is disabled for the
-- insert; each rule gets the audit row the change-audit trigger would write.
ALTER TABLE company.policies NO FORCE ROW LEVEL SECURITY;
ALTER TABLE company.audit_events NO FORCE ROW LEVEL SECURITY;
ALTER TABLE company.policies DISABLE TRIGGER policies_c07_change_guard;
ALTER TABLE company.policies DISABLE TRIGGER policies_c07_change_audit;
WITH seeded AS (
  INSERT INTO company.policies(org_id, action, risk, decision, version)
  SELECT p.org_id, s.action, s.risk, s.decision, 1
    FROM company.policies p CROSS JOIN company.tool_policy_seeds() s
   WHERE p.action = 'policy.change'
     AND NOT EXISTS (SELECT 1 FROM company.policies q
                      WHERE q.org_id = p.org_id AND q.action = s.action)
  RETURNING org_id, action, risk, decision, version
)
INSERT INTO company.audit_events(org_id, event_type, action, resource_ref, decision,
  reason_code, request_id, metadata)
SELECT org_id, 'policy', 'policy_changed', action, 'allow', 'migration_026_seed',
  company.request_id(), jsonb_build_object('risk', risk, 'decision', decision,
    'policy_version', version)
  FROM seeded;
ALTER TABLE company.policies ENABLE TRIGGER policies_c07_change_audit;
ALTER TABLE company.policies ENABLE TRIGGER policies_c07_change_guard;
ALTER TABLE company.audit_events FORCE ROW LEVEL SECURITY;
ALTER TABLE company.policies FORCE ROW LEVEL SECURITY;

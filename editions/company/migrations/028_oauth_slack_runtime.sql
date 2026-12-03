-- oaos-applied-with: 11
-- SPDX-License-Identifier: BUSL-1.1
-- Company edition: see LICENSE-COMPANY at the repository root.
--
-- ADR 0001 §3.7, §6 R5 (company-design O3; docs/spec/company-service.md §14):
-- the receiving side of the optional integrations. Applied by C10 and every
-- later phase through the maintenance path as the NOLOGIN Company owner role.
--
-- 1. company.oauth_states: one row per member-initiated OAuth consent. The
--    console keeps only the SHA-256 of the random state nonce, bound to the
--    console session (SHA-256 of the session token) and provider, valid for at
--    most 10 minutes and consumed once. The state the browser carries is also
--    HMAC-signed by the console (expiry, provider, session), so a forged,
--    replayed, expired or cross-session callback is refused before and after
--    the provider exchange. The token lands as the member's own C05 Vault row.
-- 2. company.slack_events: received Slack Events API deliveries per
--    organization and event_id (dedup across retries; a failed forward may be
--    retried, a routed or denied event is not processed twice).
-- 3. runtime_oauth_* / runtime_slack_* SECURITY DEFINER functions
--    (db-definers.sql hands every runtime_* function to oaos_company_definer).
--    A routed Slack event writes the integration/external_roundtrip audit row
--    that the C11 read-back counts; the OAuth callback writes it for C13/C14
--    from the member's session after the provider round trip.

CREATE TABLE company.oauth_states (
  state_hash char(64) PRIMARY KEY CHECK (state_hash ~ '^[0-9a-f]{64}$'),
  org_id uuid NOT NULL REFERENCES company.organizations(id),
  member_id uuid NOT NULL,
  provider text NOT NULL CHECK (provider IN ('google_workspace', 'microsoft_365')),
  session_hash char(64) NOT NULL CHECK (session_hash ~ '^[0-9a-f]{64}$'),
  created_at timestamptz NOT NULL DEFAULT now(),
  expires_at timestamptz NOT NULL,
  consumed_at timestamptz,
  request_id text NOT NULL CHECK (request_id <> ''),
  FOREIGN KEY (org_id, member_id) REFERENCES company.members(org_id, id),
  CHECK (expires_at > created_at AND expires_at <= created_at + interval '10 minutes')
);
ALTER TABLE company.oauth_states ENABLE ROW LEVEL SECURITY;
ALTER TABLE company.oauth_states FORCE ROW LEVEL SECURITY;
CREATE POLICY oauth_states_definer ON company.oauth_states
  FOR ALL TO oaos_company_definer USING (true) WITH CHECK (true);
REVOKE ALL ON company.oauth_states FROM oaos_company_runtime, PUBLIC;
GRANT SELECT, INSERT, UPDATE, DELETE ON company.oauth_states TO oaos_company_definer;

CREATE TABLE company.slack_events (
  org_id uuid NOT NULL REFERENCES company.organizations(id),
  event_id text NOT NULL CHECK (event_id ~ '^[A-Za-z0-9._-]{1,128}$'),
  team_id text NOT NULL CHECK (team_id <> ''),
  member_id uuid,
  state text NOT NULL CHECK (state IN ('routed', 'denied', 'forwarded', 'forward_failed')),
  reason text,
  received_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  request_id text NOT NULL CHECK (request_id <> ''),
  PRIMARY KEY (org_id, event_id),
  FOREIGN KEY (org_id, member_id) REFERENCES company.members(org_id, id)
);
ALTER TABLE company.slack_events ENABLE ROW LEVEL SECURITY;
ALTER TABLE company.slack_events FORCE ROW LEVEL SECURITY;
CREATE POLICY slack_events_definer ON company.slack_events
  FOR ALL TO oaos_company_definer USING (true) WITH CHECK (true);
CREATE POLICY slack_events_admin_read ON company.slack_events
  FOR SELECT USING (org_id::text = current_setting('company.org_id', true)
    AND company.c03_admin_ready());
REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON company.slack_events FROM oaos_company_runtime, PUBLIC;
GRANT SELECT, INSERT, UPDATE ON company.slack_events TO oaos_company_definer;

-- The definer reads what the Slack routing needs (no member session exists).
GRANT SELECT ON company.external_accounts, company.integration_settings,
  company.integration_apps TO oaos_company_definer;
CREATE POLICY external_accounts_definer_read ON company.external_accounts
  FOR SELECT TO oaos_company_definer USING (true);
CREATE POLICY integration_settings_definer_read ON company.integration_settings
  FOR SELECT TO oaos_company_definer USING (true);
CREATE POLICY integration_apps_definer_read ON company.integration_apps
  FOR SELECT TO oaos_company_definer USING (true);

-- The live console session of a token hash (the console_sessions_token_lookup
-- marker of 011), or NULL.
CREATE FUNCTION company.runtime_oauth_session(p_session_hash text)
RETURNS TABLE(org_id uuid, member_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
BEGIN
  IF p_session_hash IS NULL OR p_session_hash !~ '^[0-9a-f]{64}$' THEN RETURN; END IF;
  PERFORM set_config('company.console_token_hash', p_session_hash, true);
  PERFORM set_config('company.console_bootstrap', 'on', true);
  RETURN QUERY SELECT s.org_id, s.member_id FROM company.console_sessions s
    JOIN company.members m ON m.org_id = s.org_id AND m.id = s.member_id
   WHERE s.token_hash = p_session_hash AND s.revoked_at IS NULL AND s.expires_at > now()
     AND m.state = 'active';
END;
$$;

-- Record a consent start for the session's own member.
CREATE FUNCTION company.runtime_oauth_begin(p_session_hash text, p_provider text,
  p_state_hash text)
RETURNS TABLE(decision text, member_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
DECLARE
  session_row record;
  live integer;
BEGIN
  IF p_provider IS NULL OR p_provider NOT IN ('google_workspace', 'microsoft_365')
     OR p_state_hash IS NULL OR p_state_hash !~ '^[0-9a-f]{64}$' THEN
    RETURN QUERY SELECT 'invalid'::text, NULL::uuid; RETURN;
  END IF;
  SELECT s.* INTO session_row FROM company.runtime_oauth_session(p_session_hash) s;
  IF session_row.member_id IS NULL THEN
    RETURN QUERY SELECT 'no_session'::text, NULL::uuid; RETURN;
  END IF;
  PERFORM set_config('company.org_id', session_row.org_id::text, true);
  IF COALESCE((SELECT st.state FROM company.integration_settings st
        WHERE st.org_id = session_row.org_id AND st.provider = p_provider), 'skip') <> 'selected'
     OR NOT EXISTS (SELECT 1 FROM company.integration_apps a
        WHERE a.org_id = session_row.org_id AND a.provider = p_provider AND a.state = 'active') THEN
    RETURN QUERY SELECT 'not_selected'::text, NULL::uuid; RETURN;
  END IF;
  DELETE FROM company.oauth_states o WHERE o.expires_at < now() - interval '1 day';
  SELECT count(*) INTO live FROM company.oauth_states o
   WHERE o.org_id = session_row.org_id AND o.member_id = session_row.member_id
     AND o.consumed_at IS NULL AND o.expires_at > now();
  IF live >= 5 THEN
    RETURN QUERY SELECT 'too_many'::text, NULL::uuid; RETURN;
  END IF;
  INSERT INTO company.oauth_states(state_hash, org_id, member_id, provider, session_hash,
    expires_at, request_id)
  VALUES (p_state_hash, session_row.org_id, session_row.member_id, p_provider, p_session_hash,
    now() + interval '10 minutes', company.request_id());
  RETURN QUERY SELECT 'started'::text, session_row.member_id;
END;
$$;

-- Consume a state once: same session, same provider, not expired, member still
-- active, provider still selected.
CREATE FUNCTION company.runtime_oauth_consume(p_session_hash text, p_provider text,
  p_state_hash text)
RETURNS TABLE(decision text, org_id uuid, member_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
DECLARE
  row_state company.oauth_states%ROWTYPE;
  session_row record;
BEGIN
  IF p_state_hash IS NULL OR p_state_hash !~ '^[0-9a-f]{64}$' THEN
    RETURN QUERY SELECT 'invalid'::text, NULL::uuid, NULL::uuid; RETURN;
  END IF;
  SELECT o.* INTO row_state FROM company.oauth_states o
   WHERE o.state_hash = p_state_hash FOR UPDATE;
  IF NOT FOUND THEN
    RETURN QUERY SELECT 'unknown'::text, NULL::uuid, NULL::uuid; RETURN;
  END IF;
  IF row_state.consumed_at IS NOT NULL THEN
    RETURN QUERY SELECT 'replayed'::text, NULL::uuid, NULL::uuid; RETURN;
  END IF;
  -- Consumed even when refused below: a state is never tried twice.
  UPDATE company.oauth_states o SET consumed_at = now() WHERE o.state_hash = p_state_hash;
  IF row_state.expires_at <= now() THEN
    RETURN QUERY SELECT 'expired'::text, NULL::uuid, NULL::uuid; RETURN;
  END IF;
  IF row_state.session_hash IS DISTINCT FROM p_session_hash
     OR row_state.provider IS DISTINCT FROM p_provider THEN
    RETURN QUERY SELECT 'session_mismatch'::text, NULL::uuid, NULL::uuid; RETURN;
  END IF;
  SELECT s.* INTO session_row FROM company.runtime_oauth_session(p_session_hash) s;
  IF session_row.member_id IS DISTINCT FROM row_state.member_id THEN
    RETURN QUERY SELECT 'no_session'::text, NULL::uuid, NULL::uuid; RETURN;
  END IF;
  RETURN QUERY SELECT 'consumed'::text, row_state.org_id, row_state.member_id;
END;
$$;

-- A verified Slack event: dedup, route to the member of the Slack account, and
-- write the external round-trip audit for a routed event. Returns the member's
-- Project user ID and live profile for the forward.
CREATE FUNCTION company.runtime_slack_event(p_org_slug text, p_team_id text,
  p_event_id text, p_subject_id text, p_event_type text)
RETURNS TABLE(decision text, reason text, project_user_id text, profile text)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
DECLARE
  selected_org uuid;
  existing company.slack_events%ROWTYPE;
  account company.external_accounts%ROWTYPE;
  member company.members%ROWTYPE;
  live_profile text;
  why text;
BEGIN
  IF p_event_id IS NULL OR p_event_id !~ '^[A-Za-z0-9._-]{1,128}$'
     OR p_team_id IS NULL OR p_team_id !~ '^[A-Za-z0-9._-]{1,64}$'
     OR p_event_type IS NULL OR p_event_type !~ '^[a-z_.]{1,64}$' THEN
    RETURN QUERY SELECT 'invalid'::text, 'invalid'::text, NULL::text, NULL::text; RETURN;
  END IF;
  selected_org := company.runtime_profile_org(p_org_slug);
  IF selected_org IS NULL THEN
    RETURN QUERY SELECT 'invalid'::text, 'unknown_org'::text, NULL::text, NULL::text; RETURN;
  END IF;
  SELECT e.* INTO existing FROM company.slack_events e
   WHERE e.org_id = selected_org AND e.event_id = p_event_id FOR UPDATE;
  IF FOUND AND existing.state <> 'forward_failed' THEN
    RETURN QUERY SELECT 'duplicate'::text, existing.state, NULL::text, NULL::text; RETURN;
  END IF;
  IF COALESCE((SELECT st.state FROM company.integration_settings st
        WHERE st.org_id = selected_org AND st.provider = 'slack'), 'skip') <> 'selected' THEN
    why := 'not_selected';
  ELSIF NOT EXISTS (SELECT 1 FROM company.integration_apps a
        WHERE a.org_id = selected_org AND a.provider = 'slack' AND a.state = 'active'
          AND a.workspace_id = p_team_id) THEN
    why := 'workspace';
  ELSIF p_subject_id IS NULL OR p_subject_id !~ '^[A-Za-z0-9._-]{1,64}$' THEN
    why := 'no_sender';
  ELSE
    SELECT x.* INTO account FROM company.external_accounts x
     WHERE x.org_id = selected_org AND x.provider = 'slack' AND x.workspace_id = p_team_id
       AND x.subject_id = p_subject_id AND x.state = 'active';
    IF NOT FOUND THEN
      why := 'unregistered';
    ELSE
      SELECT m.* INTO member FROM company.members m
       WHERE m.org_id = selected_org AND m.id = account.member_id;
      IF member.state IS DISTINCT FROM 'active' THEN
        why := 'inactive';
      ELSIF NOT EXISTS (SELECT 1 FROM company.assistants a
          WHERE a.org_id = selected_org AND a.owner_id = member.id AND a.state = 'active') THEN
        why := 'no_assistant';
      END IF;
    END IF;
  END IF;
  INSERT INTO company.slack_events(org_id, event_id, team_id, member_id, state, reason, request_id)
  VALUES (selected_org, p_event_id, p_team_id, CASE WHEN why IS NULL THEN member.id END,
    CASE WHEN why IS NULL THEN 'routed' ELSE 'denied' END, why, company.request_id())
  ON CONFLICT (org_id, event_id) DO UPDATE SET member_id = EXCLUDED.member_id,
    state = EXCLUDED.state, reason = EXCLUDED.reason, updated_at = now(),
    request_id = EXCLUDED.request_id;
  IF why IS NOT NULL THEN
    INSERT INTO company.audit_events(org_id, event_type, action, resource_ref, decision,
      reason_code, request_id, metadata)
    VALUES (selected_org, 'integration', 'slack_event_denied', 'slack', 'deny', why,
      company.request_id(), jsonb_build_object('event_type', p_event_type));
    RETURN QUERY SELECT 'denied'::text, why, NULL::text, NULL::text; RETURN;
  END IF;
  SELECT p.profile INTO live_profile FROM company.member_profiles p
   WHERE p.org_id = selected_org AND p.member_id = member.id AND p.state = 'active';
  INSERT INTO company.audit_events(org_id, actor_id, owner_id, event_type, action,
    resource_ref, decision, reason_code, request_id, metadata)
  VALUES (selected_org, member.id, member.id, 'integration', 'external_roundtrip', 'slack',
    'allow', 'slack_event', company.request_id(),
    jsonb_build_object('event_type', p_event_type, 'routed', true));
  RETURN QUERY SELECT 'routed'::text, 'routed'::text, member.project_user_id, live_profile;
END;
$$;

CREATE FUNCTION company.runtime_slack_forwarded(p_org_slug text, p_event_id text,
  p_ok boolean)
RETURNS text
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
DECLARE selected_org uuid;
BEGIN
  selected_org := company.runtime_profile_org(p_org_slug);
  IF selected_org IS NULL OR p_ok IS NULL THEN RETURN 'invalid'; END IF;
  UPDATE company.slack_events e
     SET state = CASE WHEN p_ok THEN 'forwarded' ELSE 'forward_failed' END, updated_at = now()
   WHERE e.org_id = selected_org AND e.event_id = p_event_id AND e.state IN ('routed', 'forward_failed');
  IF NOT FOUND THEN RETURN 'not_found'; END IF;
  RETURN 'recorded';
END;
$$;

REVOKE ALL ON FUNCTION company.runtime_oauth_session(text) FROM PUBLIC;
REVOKE ALL ON FUNCTION company.runtime_oauth_begin(text, text, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION company.runtime_oauth_consume(text, text, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION company.runtime_slack_event(text, text, text, text, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION company.runtime_slack_forwarded(text, text, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION company.runtime_oauth_begin(text, text, text) TO oaos_company_runtime;
GRANT EXECUTE ON FUNCTION company.runtime_oauth_consume(text, text, text) TO oaos_company_runtime;
GRANT EXECUTE ON FUNCTION company.runtime_slack_event(text, text, text, text, text)
  TO oaos_company_runtime;
GRANT EXECUTE ON FUNCTION company.runtime_slack_forwarded(text, text, boolean)
  TO oaos_company_runtime;

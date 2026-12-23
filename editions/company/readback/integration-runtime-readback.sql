-- SPDX-License-Identifier: BUSL-1.1
-- Company edition: see LICENSE-COMPANY at the repository root.
-- ADR 0001 R5 SQL contract (migration 028): OAuth consent states and Slack event receipt.
-- Synthetic fixtures, run as the runtime role, always rolled back. Nothing secret is printed.
BEGIN;
DO $verify$
DECLARE
  org uuid := gen_random_uuid();
  slug text := 'r5-' || substr(md5(random()::text), 1, 12);
  admin_a uuid := gen_random_uuid();
  member_1 uuid := gen_random_uuid();
  member_2 uuid := gen_random_uuid();
  p_admin text := 'r5-admin-' || substr(md5(random()::text), 1, 12);
  p_member_1 text := 'r5-m1-' || substr(md5(random()::text), 1, 12);
  p_member_2 text := 'r5-m2-' || substr(md5(random()::text), 1, 12);
  session_1 text := encode(sha256(gen_random_uuid()::text::bytea), 'hex');
  session_2 text := encode(sha256(gen_random_uuid()::text::bytea), 'hex');
  state_a text := encode(sha256(gen_random_uuid()::text::bytea), 'hex');
  state_b text := encode(sha256(gen_random_uuid()::text::bytea), 'hex');
  team text := 'T' || upper(substr(md5(random()::text), 1, 8));
  event_1 text := 'Ev' || substr(md5(random()::text), 1, 10);
  event_2 text := 'Ev' || substr(md5(random()::text), 1, 10);
  event_3 text := 'Ev' || substr(md5(random()::text), 1, 10);
  r record;
  denied boolean;
  i integer;
BEGIN
  PERFORM set_config('company.request_id', gen_random_uuid()::text, true);
  PERFORM set_config('company.org_id', org::text, true);
  PERFORM set_config('company.member_id', admin_a::text, true);
  INSERT INTO company.organizations(id, slug) VALUES (org, slug);
  INSERT INTO company.members(id, org_id, project_user_id, role, state) VALUES
    (admin_a, org, p_admin, 'admin', 'active');
  INSERT INTO company.members(id, org_id, project_user_id, role, state) VALUES
    (member_1, org, p_member_1, 'member', 'active'),
    (member_2, org, p_member_2, 'member', 'active');
  IF company.set_integration_state('google_workspace', 'selected', 'r5') <> 'configured'
     OR (SELECT x.decision FROM company.configure_integration_app('google_workspace', 'r5.test',
          NULL, 'https://e.example.test/company/oauth/callback',
          ARRAY['https://www.googleapis.com/auth/gmail.readonly']) x) <> 'configured'
     OR company.set_integration_state('slack', 'selected', 'r5') <> 'configured'
     OR (SELECT x.decision FROM company.configure_integration_app('slack', team, NULL, NULL,
          '{}'::text[]) x) <> 'configured'
     OR (SELECT x.decision FROM company.bind_external_account(member_1, 'slack', team, 'U1') x)
          <> 'created' THEN
    RAISE EXCEPTION 'integration fixtures failed';
  END IF;
  INSERT INTO company.console_sessions(org_id, member_id, token_hash, csrf_hash, expires_at)
  VALUES (org, member_1, session_1, repeat('a', 64), now() + interval '1 hour'),
         (org, member_2, session_2, repeat('b', 64), now() + interval '1 hour');
  PERFORM set_config('company.member_id', member_1::text, true);
  SELECT a.assistant_id INTO r FROM company.register_personal_assistant() a;

  -- 1. The runtime role reaches the tables only through the definer functions.
  IF has_table_privilege('company.oauth_states', 'SELECT')
     OR has_table_privilege('company.oauth_states', 'INSERT')
     OR has_table_privilege('company.slack_events', 'INSERT')
     OR has_table_privilege('company.slack_events', 'UPDATE') THEN
    RAISE EXCEPTION 'runtime role can touch OAuth states or Slack events directly';
  END IF;
  IF EXISTS (SELECT 1 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
              WHERE n.nspname = 'company' AND (p.proname LIKE 'runtime\_oauth\_%'
                OR p.proname LIKE 'runtime\_slack\_%')
                AND p.proowner <> 'oaos_company_definer'::regrole) THEN
    RAISE EXCEPTION 'R5 definer functions are not owned by oaos_company_definer';
  END IF;

  -- 2. OAuth states: only a live session, only a selected suite, consumed once, same session
  --    and provider, at most five live per member.
  IF (SELECT x.decision FROM company.runtime_oauth_begin(repeat('0', 64), 'google_workspace', state_a) x) <> 'no_session'
     OR (SELECT x.decision FROM company.runtime_oauth_begin(session_1, 'microsoft_365', state_a) x) <> 'not_selected'
     OR (SELECT x.decision FROM company.runtime_oauth_begin(session_1, 'slack', state_a) x) <> 'invalid'
     OR (SELECT x.member_id FROM company.runtime_oauth_begin(session_1, 'google_workspace', state_a) x) <> member_1
     OR (SELECT x.decision FROM company.runtime_oauth_begin(session_1, 'google_workspace', state_b) x) <> 'started' THEN
    RAISE EXCEPTION 'OAuth state start rules are wrong';
  END IF;
  IF (SELECT x.decision FROM company.runtime_oauth_consume(session_2, 'google_workspace', state_a) x) <> 'session_mismatch'
     OR (SELECT x.decision FROM company.runtime_oauth_consume(session_1, 'google_workspace', state_a) x) <> 'replayed'
     OR (SELECT x.decision FROM company.runtime_oauth_consume(session_1, 'microsoft_365', state_b) x) <> 'session_mismatch'
     OR (SELECT x.decision FROM company.runtime_oauth_consume(session_1, 'google_workspace', repeat('c', 64)) x) <> 'unknown' THEN
    RAISE EXCEPTION 'OAuth state binding rules are wrong';
  END IF;
  state_b := encode(sha256(gen_random_uuid()::text::bytea), 'hex');
  PERFORM company.runtime_oauth_begin(session_1, 'google_workspace', state_b);
  SELECT x.* INTO r FROM company.runtime_oauth_consume(session_1, 'google_workspace', state_b) x;
  IF r.decision <> 'consumed' OR r.member_id <> member_1 OR r.org_id <> org
     OR (SELECT x.decision FROM company.runtime_oauth_consume(session_1, 'google_workspace', state_b) x) <> 'replayed' THEN
    RAISE EXCEPTION 'OAuth state single use is wrong';
  END IF;
  FOR i IN 1..5 LOOP
    PERFORM company.runtime_oauth_begin(session_2, 'google_workspace',
      encode(sha256(gen_random_uuid()::text::bytea), 'hex'));
  END LOOP;
  IF (SELECT x.decision FROM company.runtime_oauth_begin(session_2, 'google_workspace',
        encode(sha256(gen_random_uuid()::text::bytea), 'hex')) x) <> 'too_many' THEN
    RAISE EXCEPTION 'OAuth state start is not limited';
  END IF;
  denied := false;
  BEGIN
    INSERT INTO company.oauth_states(state_hash, org_id, member_id, provider, session_hash,
      expires_at, request_id)
    VALUES (repeat('d', 64), org, member_1, 'google_workspace', session_1,
      now() + interval '1 hour', 'r');
  EXCEPTION WHEN insufficient_privilege THEN denied := true;
  END;
  IF NOT denied THEN RAISE EXCEPTION 'runtime role inserted an OAuth state'; END IF;

  -- 3. Slack events: routed once with the round-trip audit, duplicates refused, unknown
  --    senders and other workspaces denied, a failed forward retried.
  SELECT x.* INTO r FROM company.runtime_slack_event(slug, team, event_1, 'U1', 'message') x;
  IF r.decision <> 'routed' OR r.project_user_id <> p_member_1 THEN
    RAISE EXCEPTION 'Slack event was not routed to its member';
  END IF;
  IF (SELECT x.decision FROM company.runtime_slack_event(slug, team, event_1, 'U1', 'message') x) <> 'duplicate'
     OR (SELECT x.reason FROM company.runtime_slack_event(slug, team, event_2, 'U9', 'message') x) <> 'unregistered'
     OR (SELECT x.reason FROM company.runtime_slack_event(slug, 'TOTHER', event_3, 'U1', 'message') x) <> 'workspace'
     OR (SELECT x.decision FROM company.runtime_slack_event(slug, team, 'bad id', 'U1', 'message') x) <> 'invalid' THEN
    RAISE EXCEPTION 'Slack event rules are wrong';
  END IF;
  IF company.runtime_slack_forwarded(slug, event_1, false) <> 'recorded'
     OR (SELECT x.decision FROM company.runtime_slack_event(slug, team, event_1, 'U1', 'message') x) <> 'routed'
     OR company.runtime_slack_forwarded(slug, event_1, true) <> 'recorded'
     OR (SELECT x.decision FROM company.runtime_slack_event(slug, team, event_1, 'U1', 'message') x) <> 'duplicate' THEN
    RAISE EXCEPTION 'Slack forward retry is wrong';
  END IF;
  PERFORM set_config('company.org_id', org::text, true);
  PERFORM set_config('company.member_id', admin_a::text, true);
  IF (SELECT count(*) FROM company.audit_events e WHERE e.org_id = org
        AND e.event_type = 'integration' AND e.action = 'external_roundtrip'
        AND e.resource_ref = 'slack' AND e.decision = 'allow' AND e.actor_id = member_1) < 2
     OR (SELECT count(*) FROM company.audit_events e WHERE e.org_id = org
        AND e.action = 'slack_event_denied') < 2 THEN
    RAISE EXCEPTION 'Slack audit rows are missing';
  END IF;
END;
$verify$;
ROLLBACK;

-- SPDX-License-Identifier: BUSL-1.1
-- Company edition: see LICENSE-COMPANY at the repository root.
-- C18 runtime governance SQL contract (ADR 0001 R1, migrations 025/026). Synthetic
-- fixtures, run as the runtime role, always rolled back. No token or secret is printed.
--
-- The definer functions set company.org_id for their own transaction, so this script sets
-- the session member again after every governance_* call (the service uses one connection
-- per call and never relies on that).
BEGIN;
DO $verify$
DECLARE
  org uuid := gen_random_uuid();
  slug text := 'c18-' || gen_random_uuid()::text;
  admin_a uuid := gen_random_uuid();
  admin_b uuid := gen_random_uuid();
  member_1 uuid := gen_random_uuid();
  member_2 uuid := gen_random_uuid();
  p_admin_a text := 'c18-admin-a-' || substr(md5(random()::text), 1, 12);
  p_admin_b text := 'c18-admin-b-' || substr(md5(random()::text), 1, 12);
  p_member_1 text := 'c18-member-1-' || substr(md5(random()::text), 1, 12);
  p_member_2 text := 'c18-member-2-' || substr(md5(random()::text), 1, 12);
  hash_1 text := encode(sha256(gen_random_uuid()::text::bytea), 'hex');
  hash_1b text := encode(sha256(gen_random_uuid()::text::bytea), 'hex');
  hash_shared text := encode(sha256(gen_random_uuid()::text::bytea), 'hex');
  digest_w text := encode(sha256('write-args'::bytea), 'hex');
  digest_other text := encode(sha256('other-args'::bytea), 'hex');
  ctx text := encode(sha256('ctx'::bytea), 'hex');
  r record;
  first_id uuid;
  second_id uuid;
  installed integer;
  denied boolean;
BEGIN
  PERFORM set_config('company.request_id', gen_random_uuid()::text, true);
  PERFORM set_config('company.org_id', org::text, true);
  PERFORM set_config('company.member_id', admin_a::text, true);
  INSERT INTO company.organizations(id, slug) VALUES (org, slug);
  INSERT INTO company.members(id, org_id, project_user_id, role, state) VALUES
    (admin_a, org, p_admin_a, 'admin', 'active');
  INSERT INTO company.members(id, org_id, project_user_id, role, state) VALUES
    (admin_b, org, p_admin_b, 'admin', 'active'),
    (member_1, org, p_member_1, 'member', 'active'),
    (member_2, org, p_member_2, 'member', 'active');

  -- Tool bundle: C07 bundle + every tool seed, policy.change last.
  SELECT x.policy_count INTO installed FROM company.install_default_policies() x;
  IF installed IS DISTINCT FROM 9 + (SELECT count(*)::integer FROM company.tool_policy_seeds()) THEN
    RAISE EXCEPTION 'default bundle did not install the tool rules';
  END IF;
  IF (SELECT count(*) FROM company.tool_policy_seeds()) < 20
     OR EXISTS (SELECT 1 FROM company.tool_policy_seeds() s
                 WHERE s.action !~ '^tool\.[a-z0-9_-]+\.[a-z0-9_]+$') THEN
    RAISE EXCEPTION 'tool seed names are malformed';
  END IF;
  PERFORM set_config('company.member_id', member_1::text, true);
  IF (SELECT d.decision FROM company.policy_decision('tool.file.read_file') d) <> 'allow'
     OR (SELECT d.decision FROM company.policy_decision('tool.terminal.terminal') d) <> 'approval'
     OR (SELECT d.decision FROM company.policy_decision('tool.browser.browser_vault') d) <> 'deny'
     OR (SELECT d.decision FROM company.policy_decision('mcp.github.create_issue') d) <> 'deny' THEN
    RAISE EXCEPTION 'tool bundle decisions are wrong';
  END IF;

  -- Tokens: runtime role cannot write or read them directly (no table privilege at all,
  -- not only row level security).
  IF has_table_privilege('company.governance_tokens', 'INSERT')
     OR has_table_privilege('company.governance_tokens', 'UPDATE')
     OR has_table_privilege('company.governance_tokens', 'DELETE')
     OR has_table_privilege('company.governance_tokens', 'TRUNCATE') THEN
    RAISE EXCEPTION 'runtime role can write governance tokens';
  END IF;
  IF (SELECT p.proowner::regrole::text FROM pg_proc p
       WHERE p.oid = 'company.governance_authenticate(text, text, text)'::regprocedure)
       IS DISTINCT FROM 'oaos_company_definer' THEN
    RAISE EXCEPTION 'governance definer functions are not owned by oaos_company_definer';
  END IF;
  denied := false;
  BEGIN
    INSERT INTO company.governance_tokens(org_id, profile, token_hash, request_id)
    VALUES (org, 'forged', hash_1, 'r');
  EXCEPTION WHEN insufficient_privilege THEN denied := true;
  END;
  IF NOT denied THEN RAISE EXCEPTION 'runtime inserted a governance token'; END IF;

  SELECT * INTO r FROM company.governance_issue_token(slug, 'p-member-1', p_member_1, hash_1);
  IF r.decision <> 'issued' OR r.member_id IS DISTINCT FROM member_1 THEN
    RAISE EXCEPTION 'personal token was not issued';
  END IF;
  SELECT * INTO r FROM company.governance_issue_token(slug, 'p-shared', NULL, hash_shared);
  IF r.decision <> 'issued' OR r.member_id IS NOT NULL THEN
    RAISE EXCEPTION 'shared token was not issued';
  END IF;
  IF (SELECT x.decision FROM company.governance_issue_token(slug, 'p-x', 'c18-nobody', hash_1b) x)
       <> 'unregistered' THEN
    RAISE EXCEPTION 'token bound to an unregistered member';
  END IF;
  IF (SELECT x.decision FROM company.governance_issue_token('c18-missing-org', 'p-x', NULL, hash_1b) x)
       <> 'unknown_org' THEN
    RAISE EXCEPTION 'token issued for an unknown organization';
  END IF;
  PERFORM set_config('company.org_id', org::text, true);
  PERFORM set_config('company.member_id', member_1::text, true);
  IF (SELECT count(*) FROM company.governance_tokens) <> 0 THEN
    RAISE EXCEPTION 'a member read governance tokens';
  END IF;

  -- Authentication: token + profile + actor.
  SELECT * INTO r FROM company.governance_authenticate(hash_1, 'p-member-1', p_member_1);
  IF r.decision <> 'allow' OR r.member_id IS DISTINCT FROM member_1 OR r.org_id IS DISTINCT FROM org THEN
    RAISE EXCEPTION 'bound actor was not authenticated';
  END IF;
  IF (SELECT x.decision FROM company.governance_authenticate(hash_1, 'p-member-1', p_member_2) x)
       <> 'actor_mismatch' THEN
    RAISE EXCEPTION 'another member used a personal token';
  END IF;
  IF (SELECT x.decision FROM company.governance_authenticate(hash_1, 'p-shared', p_member_1) x)
       <> 'invalid_token' THEN
    RAISE EXCEPTION 'a token was accepted for another profile';
  END IF;
  IF (SELECT x.decision FROM company.governance_authenticate(hash_shared, 'p-shared', p_member_2) x)
       <> 'allow' THEN
    RAISE EXCEPTION 'shared profile rejected an active member';
  END IF;
  IF (SELECT x.decision FROM company.governance_authenticate(hash_shared, 'p-shared', 'c18-ghost') x)
       <> 'unregistered_actor' THEN
    RAISE EXCEPTION 'unregistered actor was accepted';
  END IF;
  -- Re-issue revokes the earlier token; revoke ends the profile.
  PERFORM company.governance_issue_token(slug, 'p-member-1', p_member_1, hash_1b);
  IF (SELECT x.decision FROM company.governance_authenticate(hash_1, 'p-member-1', p_member_1) x)
       <> 'invalid_token'
     OR (SELECT x.decision FROM company.governance_authenticate(hash_1b, 'p-member-1', p_member_1) x)
       <> 'allow' THEN
    RAISE EXCEPTION 're-issued token did not replace the old one';
  END IF;
  IF (SELECT x.decision FROM company.governance_revoke_token(slug, 'p-member-1') x) <> 'revoked'
     OR (SELECT x.decision FROM company.governance_authenticate(hash_1b, 'p-member-1', p_member_1) x)
       <> 'invalid_token'
     OR (SELECT x.decision FROM company.governance_revoke_token(slug, 'p-member-1') x) <> 'not_found' THEN
    RAISE EXCEPTION 'revoked token still authenticates';
  END IF;

  -- Decisions as member 1.
  PERFORM set_config('company.org_id', org::text, true);
  PERFORM set_config('company.member_id', member_1::text, true);
  SELECT * INTO r FROM company.governance_authorize('tool.file.read_file', digest_w, ctx);
  IF r.decision <> 'allow' OR r.reason_code <> 'policy_allow' THEN
    RAISE EXCEPTION 'read tool was not allowed';
  END IF;
  SELECT * INTO r FROM company.governance_authorize('tool.browser.browser_vault', digest_w, ctx);
  IF r.decision <> 'deny' OR r.reason_code <> 'policy_deny' THEN
    RAISE EXCEPTION 'credential tool was not denied';
  END IF;
  SELECT * INTO r FROM company.governance_authorize('mcp.github.create_issue', digest_w, ctx);
  IF r.decision <> 'deny' OR r.reason_code <> 'default_deny' THEN
    RAISE EXCEPTION 'unknown MCP tool was not default-denied';
  END IF;
  SELECT * INTO r FROM company.governance_authorize('tool.file.read_file', digest_w, ctx,
    NULL, gen_random_uuid(), gen_random_uuid(), 'google', gen_random_uuid());
  IF r.decision <> 'deny' OR r.reason_code <> 'identity_denied' THEN
    RAISE EXCEPTION 'foreign identity binding was not denied';
  END IF;

  -- JIT: pending, same request on retry, decided by another administrator, consumed once.
  SELECT * INTO r FROM company.governance_authorize('tool.terminal.terminal', digest_w, ctx);
  IF r.decision <> 'pending' OR r.reason_code <> 'approval_requested' OR r.approval_id IS NULL
     OR r.expires_at > now() + interval '10 minutes' THEN
    RAISE EXCEPTION 'approval tool did not create a pending request';
  END IF;
  first_id := r.approval_id;
  SELECT * INTO r FROM company.governance_authorize('tool.terminal.terminal', digest_w, ctx);
  IF r.decision <> 'pending' OR r.approval_id IS DISTINCT FROM first_id THEN
    RAISE EXCEPTION 'retry created a duplicate request';
  END IF;
  IF (SELECT x.decision FROM company.decide_approval(first_id, true) x) <> 'not_admin' THEN
    RAISE EXCEPTION 'the requester decided their own request';
  END IF;
  SELECT * INTO r FROM company.governance_request_approval('tool.terminal.terminal', digest_w, ctx);
  IF r.decision <> 'existing' OR r.approval_id IS DISTINCT FROM first_id THEN
    RAISE EXCEPTION 'explicit request did not return the live request';
  END IF;
  PERFORM set_config('company.member_id', admin_a::text, true);
  IF (SELECT x.decision FROM company.decide_approval(first_id, true) x) <> 'approved' THEN
    RAISE EXCEPTION 'another administrator could not approve';
  END IF;
  PERFORM set_config('company.member_id', member_1::text, true);
  -- A different argument digest never uses the approval.
  SELECT * INTO r FROM company.governance_authorize('tool.terminal.terminal', digest_other, ctx);
  IF r.decision <> 'pending' OR r.approval_id = first_id THEN
    RAISE EXCEPTION 'approval was used for different arguments';
  END IF;
  SELECT * INTO r FROM company.governance_authorize('tool.terminal.terminal', digest_other, ctx, first_id);
  IF r.decision <> 'deny' OR r.reason_code <> 'binding_mismatch' THEN
    RAISE EXCEPTION 'explicit approval for other arguments was not refused';
  END IF;
  SELECT * INTO r FROM company.governance_authorize('tool.terminal.terminal', digest_w, ctx);
  IF r.decision <> 'allow' OR r.reason_code <> 'approval_consumed' OR r.approval_id <> first_id THEN
    RAISE EXCEPTION 'approved request was not consumed on retry';
  END IF;
  SELECT * INTO r FROM company.governance_authorize('tool.terminal.terminal', digest_w, ctx);
  IF r.decision <> 'pending' OR r.approval_id = first_id THEN
    RAISE EXCEPTION 'a consumed approval was used twice';
  END IF;
  second_id := r.approval_id;
  SELECT * INTO r FROM company.governance_authorize('tool.terminal.terminal', digest_w, ctx, first_id);
  IF r.decision <> 'deny' OR r.reason_code <> 'reused' THEN
    RAISE EXCEPTION 'explicit reuse was not refused';
  END IF;

  -- An administrator's own request needs the other administrator.
  PERFORM set_config('company.member_id', admin_b::text, true);
  SELECT * INTO r FROM company.governance_authorize('tool.file.write_file', digest_w, ctx);
  IF r.decision <> 'pending' THEN RAISE EXCEPTION 'admin request was not pending'; END IF;
  first_id := r.approval_id;
  IF (SELECT x.decision FROM company.decide_approval(first_id, true) x) <> 'self_denied' THEN
    RAISE EXCEPTION 'administrator approved their own request';
  END IF;
  PERFORM set_config('company.member_id', admin_a::text, true);
  IF (SELECT x.decision FROM company.decide_approval(first_id, false) x) <> 'denied' THEN
    RAISE EXCEPTION 'administrator could not deny';
  END IF;
  PERFORM set_config('company.member_id', admin_b::text, true);
  SELECT * INTO r FROM company.governance_authorize('tool.file.write_file', digest_w, ctx, first_id);
  IF r.decision <> 'deny' OR r.reason_code <> 'approval_denied' THEN
    RAISE EXCEPTION 'denied approval was usable';
  END IF;

  -- Expiry: a request created already at its deadline is never pending or usable.
  PERFORM set_config('company.member_id', member_2::text, true);
  INSERT INTO company.approvals(org_id, requester_id, action, resource_digest,
    context_digest, policy_version, expires_at)
  SELECT org, member_2, 'tool.file.patch', digest_w, ctx, p.version, now()
    FROM company.policies p WHERE p.org_id = org AND p.action = 'tool.file.patch'
  RETURNING id INTO first_id;
  SELECT * INTO r FROM company.governance_authorize('tool.file.patch', digest_w, ctx, first_id);
  IF r.decision <> 'deny' OR r.reason_code <> 'expired' THEN
    RAISE EXCEPTION 'expired request was reported as usable';
  END IF;
  SELECT * INTO r FROM company.governance_authorize('tool.file.patch', digest_w, ctx);
  IF r.decision <> 'pending' OR r.approval_id = first_id THEN
    RAISE EXCEPTION 'expired request was reused';
  END IF;

  -- Runtime audit summary carries the request ID of the call; secrets are refused.
  PERFORM company.c07_record_audit('runtime', 'tool_call', 'tool.file.read_file', 'ok', NULL,
    NULL, jsonb_build_object('duration_ms', 3, 'profile', 'p-shared'));
  IF NOT EXISTS (SELECT 1 FROM company.audit_events e
                  WHERE e.org_id = org AND e.event_type = 'runtime'
                    AND e.request_id = current_setting('company.request_id')) THEN
    RAISE EXCEPTION 'runtime audit did not carry the request ID';
  END IF;
  denied := false;
  BEGIN
    PERFORM company.c07_record_audit('runtime', 'tool_call', NULL, 'ok', NULL, NULL,
      jsonb_build_object('args', jsonb_build_object('api_key', 'x')));
  EXCEPTION WHEN raise_exception THEN denied := true;
  END;
  IF NOT denied THEN RAISE EXCEPTION 'runtime audit accepted a secret field'; END IF;
END;
$verify$;
ROLLBACK;

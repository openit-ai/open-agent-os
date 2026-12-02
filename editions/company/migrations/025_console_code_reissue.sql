-- oaos-applied-with: 11
-- SPDX-License-Identifier: BUSL-1.1
-- Company edition: see LICENSE-COMPANY at the repository root.
--
-- One-time code re-issue and request IDs (docs/spec/company-service.md D-DB1,
-- D-DB2). Applied by C10 and every later phase through the maintenance path as
-- the NOLOGIN Company owner role (a member of oaos_company_definer, so the
-- replaced definer functions keep their owner).
--
-- D-DB1: console_start_setup and console_begin_login inserted a new code but
--   left the earlier codes valid until they expired. A re-issued code now
--   supersedes every live code of the same G10 setup (organization) or the
--   same member login in the same transaction: the old rows are marked
--   consumed (so the consuming functions refuse them unchanged) and
--   superseded_at records why.
-- D-DB2: the code rows took gen_random_uuid() as request_id, so a code could
--   not be joined to the HTTP request that issued it (the audit rows already
--   received it through the 015 trigger). Both functions now store
--   company.request_id(): the company.request_id GUC both console services set
--   as the first statement of every call, or the transaction fallback.
--
-- Function bodies are those of 011 with only these two changes.

ALTER TABLE company.console_setup_codes ADD COLUMN superseded_at timestamptz;
ALTER TABLE company.console_setup_codes ADD CONSTRAINT console_setup_codes_superseded_check
  CHECK (superseded_at IS NULL OR consumed_at IS NOT NULL);
ALTER TABLE company.console_login_codes ADD COLUMN superseded_at timestamptz;
ALTER TABLE company.console_login_codes ADD CONSTRAINT console_login_codes_superseded_check
  CHECK (superseded_at IS NULL OR consumed_at IS NOT NULL);

CREATE OR REPLACE FUNCTION company.console_start_setup(p_slug text, p_project_user_id text,
  p_code_hash text, p_ttl interval DEFAULT interval '10 minutes')
RETURNS TABLE(decision text, org_id uuid, expires_at timestamptz)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
DECLARE
  selected_org uuid;
  setup company.console_setup%ROWTYPE;
  deadline timestamptz;
  org_count integer;
BEGIN
  IF p_slug IS NULL OR p_slug !~ '^[a-z0-9][a-z0-9-]{1,62}$'
     OR p_project_user_id IS NULL OR p_project_user_id = ''
     OR p_code_hash IS NULL OR p_code_hash !~ '^[0-9a-f]{64}$'
     OR p_ttl IS NULL OR p_ttl <= interval '0' OR p_ttl > interval '10 minutes' THEN
    RETURN QUERY SELECT 'invalid'::text, NULL::uuid, NULL::timestamptz;
    RETURN;
  END IF;
  PERFORM set_config('company.console_bootstrap', 'on', true);
  SELECT count(*) INTO org_count FROM company.organizations;
  IF org_count > 1 THEN
    RETURN QUERY SELECT 'conflict'::text, NULL::uuid, NULL::timestamptz;
    RETURN;
  END IF;
  IF org_count = 0 THEN
    selected_org := gen_random_uuid();
    PERFORM set_config('company.org_id', selected_org::text, true);
    INSERT INTO company.organizations(id, slug) VALUES (selected_org, p_slug);
    INSERT INTO company.console_setup(org_id, state) VALUES (selected_org, 'pending');
  ELSE
    SELECT id INTO selected_org FROM company.organizations ORDER BY created_at LIMIT 1;
    PERFORM set_config('company.org_id', selected_org::text, true);
    SELECT s.* INTO setup FROM company.console_setup s
      WHERE s.org_id = selected_org FOR UPDATE;
    IF NOT FOUND THEN
      INSERT INTO company.console_setup(org_id, state) VALUES (selected_org, 'pending');
      SELECT s.* INTO setup FROM company.console_setup s WHERE s.org_id = selected_org;
    ELSIF setup.state = 'complete' THEN
      RETURN QUERY SELECT 'already_complete'::text, selected_org, NULL::timestamptz;
      RETURN;
    ELSIF setup.state = 'admin_created' THEN
      RETURN QUERY SELECT 'admin_exists'::text, selected_org, NULL::timestamptz;
      RETURN;
    END IF;
  END IF;
  IF company.console_locked(selected_org, p_project_user_id) THEN
    RETURN QUERY SELECT 'locked'::text, selected_org, NULL::timestamptz;
    RETURN;
  END IF;
  deadline := now() + p_ttl;
  UPDATE company.console_setup s
     SET requested_project_user_id = p_project_user_id
   WHERE s.org_id = selected_org;
  -- D-DB1: only the newest initial-administrator code of the organization is live.
  UPDATE company.console_setup_codes c
     SET consumed_at = now(), superseded_at = now()
   WHERE c.org_id = selected_org AND c.consumed_at IS NULL;
  INSERT INTO company.console_setup_codes(org_id, project_user_id, code_hash,
    expires_at, request_id)
  VALUES (selected_org, p_project_user_id, p_code_hash, deadline,
    company.request_id());
  INSERT INTO company.audit_events(org_id, event_type, action, resource_ref,
    decision, request_id, metadata)
  VALUES (selected_org, 'console_setup', 'code_issued', p_project_user_id,
    'allow', gen_random_uuid()::text, jsonb_build_object('purpose', 'initial_admin'));
  RETURN QUERY SELECT 'issued'::text, selected_org, deadline;
END;
$$;

CREATE OR REPLACE FUNCTION company.console_begin_login(p_project_user_id text, p_code_hash text,
  p_ttl interval DEFAULT interval '10 minutes')
RETURNS TABLE(decision text, org_id uuid, member_id uuid, expires_at timestamptz)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
DECLARE
  candidate RECORD;
  candidate_org uuid;
  match_count integer;
  deadline timestamptz;
BEGIN
  IF p_project_user_id IS NULL OR p_project_user_id = ''
     OR p_code_hash IS NULL OR p_code_hash !~ '^[0-9a-f]{64}$'
     OR p_ttl IS NULL OR p_ttl <= interval '0' OR p_ttl > interval '10 minutes' THEN
    RETURN QUERY SELECT 'invalid'::text, NULL::uuid, NULL::uuid, NULL::timestamptz;
    RETURN;
  END IF;
  SELECT count(DISTINCT s.org_id), min(s.org_id::text)::uuid INTO match_count, candidate_org
    FROM company.console_setup s
   WHERE s.state = 'complete';
  IF match_count = 0 THEN
    RETURN QUERY SELECT 'denied'::text, NULL::uuid, NULL::uuid, NULL::timestamptz;
    RETURN;
  END IF;
  IF match_count > 1 THEN
    RETURN QUERY SELECT 'conflict'::text, NULL::uuid, NULL::uuid, NULL::timestamptz;
    RETURN;
  END IF;
  PERFORM set_config('company.org_id', candidate_org::text, true);
  PERFORM set_config('company.console_bootstrap', 'on', true);
  SELECT count(*) INTO match_count
    FROM company.members m
    JOIN company.organizations o ON o.id = m.org_id
   WHERE m.org_id = candidate_org AND m.project_user_id = p_project_user_id
     AND m.state = 'active' AND o.state = 'active';
  IF match_count = 0 THEN
    RETURN QUERY SELECT 'denied'::text, NULL::uuid, NULL::uuid, NULL::timestamptz;
    RETURN;
  END IF;
  IF match_count > 1 THEN
    RETURN QUERY SELECT 'conflict'::text, NULL::uuid, NULL::uuid, NULL::timestamptz;
    RETURN;
  END IF;
  SELECT m.org_id, m.id AS member_id INTO candidate
    FROM company.members m
    JOIN company.organizations o ON o.id = m.org_id
   WHERE m.org_id = candidate_org AND m.project_user_id = p_project_user_id
     AND m.state = 'active' AND o.state = 'active';
  IF company.console_locked(candidate.org_id, p_project_user_id) THEN
    RETURN QUERY SELECT 'locked'::text, candidate.org_id, candidate.member_id,
      NULL::timestamptz;
    RETURN;
  END IF;
  deadline := now() + p_ttl;
  -- D-DB1: only the newest login code of the member is live.
  UPDATE company.console_login_codes c
     SET consumed_at = now(), superseded_at = now()
   WHERE c.org_id = candidate.org_id AND c.member_id = candidate.member_id
     AND c.consumed_at IS NULL;
  INSERT INTO company.console_login_codes(org_id, member_id, code_hash,
    expires_at, request_id)
  VALUES (candidate.org_id, candidate.member_id, p_code_hash, deadline,
    company.request_id());
  INSERT INTO company.audit_events(org_id, actor_id, event_type, action,
    resource_ref, decision, request_id)
  VALUES (candidate.org_id, candidate.member_id, 'console_login',
    'code_issued', candidate.member_id::text, 'allow', gen_random_uuid()::text);
  RETURN QUERY SELECT 'issued'::text, candidate.org_id, candidate.member_id, deadline;
END;
$$;

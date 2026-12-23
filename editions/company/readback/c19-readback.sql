-- SPDX-License-Identifier: BUSL-1.1
-- Company edition: see LICENSE-COMPANY at the repository root.
-- C19 member profile SQL contract (ADR 0001 R3, migration 027). Synthetic fixtures, run as
-- the runtime role, always rolled back. No token or credential is printed.
--
-- Two members cannot use each other's credentials: each member's Vault rows are readable
-- only in that member's session (C05 row level security), a member-bound governance token
-- rejects every other actor, a profile name belongs to one member, and a member leaving
-- 'active' revokes the profile, its token and the member's credentials at once.
BEGIN;
DO $verify$
DECLARE
  org uuid := gen_random_uuid();
  slug text := 'c19-' || substr(md5(random()::text), 1, 12);
  admin_a uuid := gen_random_uuid();
  member_1 uuid := gen_random_uuid();
  member_2 uuid := gen_random_uuid();
  p_admin_a text := 'c19-admin-a-' || substr(md5(random()::text), 1, 12);
  p_member_1 text := 'c19-member-1-' || substr(md5(random()::text), 1, 12);
  p_member_2 text := 'c19-member-2-' || substr(md5(random()::text), 1, 12);
  profile_1 text := 'c19-p1-' || substr(md5(random()::text), 1, 12);
  profile_2 text := 'c19-p2-' || substr(md5(random()::text), 1, 12);
  hash_1 text := encode(sha256(gen_random_uuid()::text::bytea), 'hex');
  hash_2 text := encode(sha256(gen_random_uuid()::text::bytea), 'hex');
  assistant_1 uuid;
  assistant_2 uuid;
  secret_1 uuid;
  secret_2 uuid;
  r record;
  denied boolean;
BEGIN
  PERFORM set_config('company.request_id', gen_random_uuid()::text, true);
  PERFORM set_config('company.org_id', org::text, true);
  PERFORM set_config('company.member_id', admin_a::text, true);
  INSERT INTO company.organizations(id, slug) VALUES (org, slug);
  INSERT INTO company.members(id, org_id, project_user_id, role, state) VALUES
    (admin_a, org, p_admin_a, 'admin', 'active');
  INSERT INTO company.members(id, org_id, project_user_id, role, state) VALUES
    (member_1, org, p_member_1, 'member', 'active'),
    (member_2, org, p_member_2, 'member', 'active');
  -- Each member's own assistant and own Vault row (synthetic envelopes).
  PERFORM set_config('company.member_id', member_1::text, true);
  SELECT a.assistant_id INTO assistant_1 FROM company.register_personal_assistant() a;
  SELECT s.secret_id INTO secret_1 FROM company.store_personal_secret('google_workspace',
    'oauth_delegation', decode(repeat('a1', 40), 'hex'), decode(repeat('01', 12), 'hex'), 1) s;
  PERFORM set_config('company.member_id', member_2::text, true);
  SELECT a.assistant_id INTO assistant_2 FROM company.register_personal_assistant() a;
  SELECT s.secret_id INTO secret_2 FROM company.store_personal_secret('google_workspace',
    'oauth_delegation', decode(repeat('b2', 40), 'hex'), decode(repeat('02', 12), 'hex'), 1) s;
  IF assistant_1 IS NULL OR assistant_2 IS NULL OR secret_1 IS NULL OR secret_2 IS NULL THEN
    RAISE EXCEPTION 'credential fixtures failed';
  END IF;

  -- 1. The runtime role cannot write the profile registry; the definer functions belong to
  --    oaos_company_definer.
  IF has_table_privilege('company.member_profiles', 'INSERT')
     OR has_table_privilege('company.member_profiles', 'UPDATE')
     OR has_table_privilege('company.member_profiles', 'DELETE')
     OR has_table_privilege('company.member_profiles', 'TRUNCATE') THEN
    RAISE EXCEPTION 'runtime role can write member profiles';
  END IF;
  IF EXISTS (SELECT 1 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
              WHERE n.nspname = 'company' AND p.proname LIKE 'runtime\_profile\_%'
                AND p.proowner <> 'oaos_company_definer'::regrole) THEN
    RAISE EXCEPTION 'runtime_profile definer functions are not owned by oaos_company_definer';
  END IF;
  denied := false;
  BEGIN
    INSERT INTO company.member_profiles(org_id, member_id, profile, platform, request_id)
    VALUES (org, member_1, 'forged', 'mattermost', 'r');
  EXCEPTION WHEN insufficient_privilege THEN denied := true;
  END;
  IF NOT denied THEN RAISE EXCEPTION 'runtime role inserted a profile'; END IF;

  -- 2. One live profile per member, one member per profile name.
  IF (SELECT x.decision FROM company.runtime_profile_register(slug, p_member_1, profile_1,
        'mattermost') x) <> 'registered'
     OR (SELECT x.decision FROM company.runtime_profile_register(slug, p_member_1, profile_1,
        'mattermost') x) <> 'existing'
     OR (SELECT x.decision FROM company.runtime_profile_register(slug, p_member_2, profile_1,
        'mattermost') x) <> 'conflict'
     OR (SELECT x.decision FROM company.runtime_profile_register(slug, p_member_1, profile_2,
        'mattermost') x) <> 'conflict'
     OR (SELECT x.decision FROM company.runtime_profile_register(slug, p_member_2, profile_2,
        'mattermost') x) <> 'registered'
     OR (SELECT x.decision FROM company.runtime_profile_register(slug, 'c19-nobody',
        'c19-ghost', 'mattermost') x) <> 'unregistered'
     OR (SELECT x.decision FROM company.runtime_profile_register(slug, p_member_1, 'default',
        'mattermost') x) <> 'invalid'
     OR (SELECT x.decision FROM company.runtime_profile_register(slug, p_member_1, 'Bad Name',
        'mattermost') x) <> 'invalid' THEN
    RAISE EXCEPTION 'profile registration rules are wrong';
  END IF;
  IF (SELECT x.decision FROM company.governance_issue_token(slug, profile_1, p_member_1, hash_1) x)
       <> 'issued'
     OR (SELECT x.decision FROM company.governance_issue_token(slug, profile_2, p_member_2, hash_2) x)
       <> 'issued' THEN
    RAISE EXCEPTION 'profile tokens were not issued';
  END IF;
  SELECT count(*) AS n, count(*) FILTER (WHERE l.token_bound AND l.token_hash IS NOT NULL
      AND l.assistant_active AND l.profile_state = 'active') AS ready
    INTO r FROM company.runtime_profile_list(slug) l;
  IF r.n <> 2 OR r.ready <> 2 THEN
    RAISE EXCEPTION 'profile list is wrong';
  END IF;

  -- 3. Two members cannot use each other's credentials.
  PERFORM set_config('company.org_id', org::text, true);
  PERFORM set_config('company.member_id', member_1::text, true);
  IF (SELECT count(*) FROM company.secrets s WHERE s.owner_id = member_2) <> 0
     OR (SELECT count(*) FROM company.secrets s WHERE s.id = secret_1) <> 1 THEN
    RAISE EXCEPTION 'member 1 reads another member''s Vault row';
  END IF;
  IF (SELECT f.decision FROM company.fetch_personal_secret_envelope(secret_2, assistant_1) f)
       <> 'denied'
     OR (SELECT f.decision FROM company.fetch_personal_secret_envelope(secret_2, assistant_2) f)
       <> 'denied'
     OR (SELECT f.decision FROM company.fetch_personal_secret_envelope(secret_1, assistant_1) f)
       <> 'found' THEN
    RAISE EXCEPTION 'cross-member credential fetch was not denied';
  END IF;
  IF (SELECT count(*) FROM company.member_profiles p WHERE p.member_id = member_2) <> 0
     OR (SELECT count(*) FROM company.member_profiles p WHERE p.member_id = member_1) <> 1 THEN
    RAISE EXCEPTION 'member reads another member''s profile row';
  END IF;
  PERFORM set_config('company.member_id', member_2::text, true);
  IF (SELECT count(*) FROM company.secrets s WHERE s.owner_id = member_1) <> 0 THEN
    RAISE EXCEPTION 'member 2 reads another member''s Vault row';
  END IF;
  IF (SELECT a.decision FROM company.governance_authenticate(hash_1, profile_1, p_member_2) a)
       <> 'actor_mismatch'
     OR (SELECT a.decision FROM company.governance_authenticate(hash_2, profile_1, p_member_2) a)
       <> 'invalid_token'
     OR (SELECT a.decision FROM company.governance_authenticate(hash_2, profile_2, p_member_2) a)
       <> 'allow' THEN
    RAISE EXCEPTION 'profile token accepted another member';
  END IF;

  -- 4. A member leaving 'active' revokes the profile, its token and the credentials.
  PERFORM set_config('company.org_id', org::text, true);
  PERFORM set_config('company.member_id', admin_a::text, true);
  UPDATE company.members SET state = 'suspended' WHERE id = member_1;
  SELECT l.* INTO r FROM company.runtime_profile_list(slug) l WHERE l.profile = profile_1;
  IF r.profile_state <> 'revoked' OR r.token_hash IS NOT NULL OR r.member_state <> 'suspended'
     OR r.assistant_active THEN
    RAISE EXCEPTION 'member suspension did not revoke the profile and token';
  END IF;
  IF (SELECT a.decision FROM company.governance_authenticate(hash_1, profile_1, p_member_1) a)
       <> 'invalid_token' THEN
    RAISE EXCEPTION 'suspended member token still authenticates';
  END IF;
  PERFORM set_config('company.org_id', org::text, true);
  IF EXISTS (SELECT 1 FROM company.secrets s WHERE s.id = secret_1 AND s.state = 'active') THEN
    RAISE EXCEPTION 'suspended member credential is still active';
  END IF;

  -- 5. Explicit revocation revokes the profile token too; the name is then free.
  IF (SELECT x.decision FROM company.runtime_profile_revoke(slug, profile_2) x) <> 'revoked'
     OR (SELECT x.decision FROM company.runtime_profile_revoke(slug, profile_2) x) <> 'not_found'
     OR (SELECT a.decision FROM company.governance_authenticate(hash_2, profile_2, p_member_2) a)
       <> 'invalid_token' THEN
    RAISE EXCEPTION 'profile revocation did not revoke its token';
  END IF;
  IF (SELECT x.decision FROM company.runtime_profile_register(slug, p_member_2, profile_2,
        'mattermost') x) <> 'registered'
     OR company.runtime_profile_synced(slug, profile_2, 1, 0) <> 'recorded'
     OR company.runtime_profile_synced(slug, profile_1, 1, 0) <> 'not_found' THEN
    RAISE EXCEPTION 'profile re-registration or sync record is wrong';
  END IF;
  PERFORM set_config('company.org_id', org::text, true);
  PERFORM set_config('company.member_id', admin_a::text, true);
  IF (SELECT count(*) FROM company.audit_events e WHERE e.org_id = org
        AND e.event_type = 'governance'
        AND e.action IN ('profile_registered', 'profile_revoked', 'profile_synced')) < 4 THEN
    RAISE EXCEPTION 'profile audit rows are missing';
  END IF;
END;
$verify$;
ROLLBACK;

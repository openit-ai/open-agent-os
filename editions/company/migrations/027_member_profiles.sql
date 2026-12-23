-- oaos-applied-with: 11
-- SPDX-License-Identifier: BUSL-1.1
-- Company edition: see LICENSE-COMPANY at the repository root.
--
-- C19 member profiles (ADR 0001 §3.5, §6 R3; docs/spec/company-service.md §12).
-- Applied by C10 and every later phase through the maintenance path as the
-- NOLOGIN Company owner role; the C19 phase gates on it.
--
-- One Hermes profile per member. `oaos-company profile provision|revoke|sync`
-- creates the profile with the Hermes CLI, routes the member's Project user ID
-- to it (gateway.profile_routes), installs the pinned oaos-governance plugin,
-- issues a member-bound governance token and writes only short-lived access
-- tokens from the member's own Vault rows into the profile .env.
--
-- 1. company.member_profiles: the registry. At most one live profile per
--    member and one live member per profile name. The runtime role has no
--    write privilege; the runtime_profile_* SECURITY DEFINER functions
--    (db-definers.sql hands them to oaos_company_definer) write it.
-- 2. A member leaving 'active' (suspension, departure, C17 revocation)
--    revokes the member's profiles and every governance token bound to the
--    member in the same transaction. The plugin then blocks every tool call
--    and the next sync removes the credentials from the profile .env.
-- 3. Credentials stay where C05 put them: the sync reads a member's own
--    envelopes as the runtime role under that member's session context, so
--    the C05 row level security (owner, active member, active assistant) and
--    the AES-GCM additional data (organization, owner, provider, purpose)
--    both bind each envelope to its owner.

CREATE TABLE company.member_profiles (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  org_id uuid NOT NULL REFERENCES company.organizations(id),
  member_id uuid NOT NULL,
  profile text NOT NULL CHECK (profile ~ '^[a-z0-9][a-z0-9_-]{0,63}$'),
  platform text NOT NULL CHECK (platform ~ '^[a-z][a-z0-9_]{0,31}$'),
  state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'revoked')),
  provisioned_at timestamptz NOT NULL DEFAULT now(),
  revoked_at timestamptz,
  synced_at timestamptz,
  request_id text NOT NULL CHECK (request_id <> ''),
  FOREIGN KEY (org_id, member_id) REFERENCES company.members(org_id, id),
  CHECK ((state = 'revoked') = (revoked_at IS NOT NULL))
);
CREATE UNIQUE INDEX member_profiles_live_profile
  ON company.member_profiles(org_id, profile) WHERE state = 'active';
CREATE UNIQUE INDEX member_profiles_live_member
  ON company.member_profiles(org_id, member_id) WHERE state = 'active';
ALTER TABLE company.member_profiles ENABLE ROW LEVEL SECURITY;
ALTER TABLE company.member_profiles FORCE ROW LEVEL SECURITY;
CREATE POLICY member_profiles_definer ON company.member_profiles
  FOR ALL TO oaos_company_definer USING (true) WITH CHECK (true);
CREATE POLICY member_profiles_read ON company.member_profiles
  FOR SELECT USING (org_id::text = current_setting('company.org_id', true)
    AND (company.c03_admin_ready()
         OR member_id::text = current_setting('company.member_id', true)));
REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON company.member_profiles
  FROM oaos_company_runtime, PUBLIC;
GRANT SELECT, INSERT, UPDATE ON company.member_profiles TO oaos_company_definer;

-- Shared organization lookup of the definer functions (sets the marker and
-- the organization for the caller's transaction, like governance_*).
CREATE FUNCTION company.runtime_profile_org(p_org_slug text) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
DECLARE selected_org uuid;
BEGIN
  IF p_org_slug IS NULL OR p_org_slug !~ '^[a-z0-9][a-z0-9-]{1,62}$' THEN
    RETURN NULL;
  END IF;
  PERFORM set_config('company.console_bootstrap', 'on', true);
  SELECT o.id INTO selected_org FROM company.organizations o
   WHERE o.slug = p_org_slug AND o.state = 'active';
  IF selected_org IS NOT NULL THEN
    PERFORM set_config('company.org_id', selected_org::text, true);
  END IF;
  RETURN selected_org;
END;
$$;

-- Register (or confirm) the member's profile. 'existing' when this member
-- already has this profile; 'conflict' when the member has another live
-- profile or the name belongs to another member.
CREATE FUNCTION company.runtime_profile_register(p_org_slug text, p_project_user_id text,
  p_profile text, p_platform text)
RETURNS TABLE(decision text, member_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
DECLARE
  selected_org uuid;
  member company.members%ROWTYPE;
  live company.member_profiles%ROWTYPE;
BEGIN
  IF p_profile IS NULL OR p_profile !~ '^[a-z0-9][a-z0-9_-]{0,63}$' OR p_profile = 'default'
     OR p_platform IS NULL OR p_platform !~ '^[a-z][a-z0-9_]{0,31}$'
     OR p_project_user_id IS NULL OR p_project_user_id !~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$' THEN
    RETURN QUERY SELECT 'invalid'::text, NULL::uuid; RETURN;
  END IF;
  selected_org := company.runtime_profile_org(p_org_slug);
  IF selected_org IS NULL THEN
    RETURN QUERY SELECT 'unknown_org'::text, NULL::uuid; RETURN;
  END IF;
  SELECT m.* INTO member FROM company.members m
   WHERE m.org_id = selected_org AND m.project_user_id = p_project_user_id
     AND m.state = 'active';
  IF NOT FOUND THEN
    RETURN QUERY SELECT 'unregistered'::text, NULL::uuid; RETURN;
  END IF;
  SELECT p.* INTO live FROM company.member_profiles p
   WHERE p.org_id = selected_org AND p.state = 'active'
     AND (p.member_id = member.id OR p.profile = p_profile)
   FOR UPDATE;
  IF FOUND THEN
    IF live.member_id = member.id AND live.profile = p_profile
       AND live.platform = p_platform THEN
      RETURN QUERY SELECT 'existing'::text, member.id; RETURN;
    END IF;
    RETURN QUERY SELECT 'conflict'::text, NULL::uuid; RETURN;
  END IF;
  INSERT INTO company.member_profiles(org_id, member_id, profile, platform, request_id)
  VALUES (selected_org, member.id, p_profile, p_platform, company.request_id());
  INSERT INTO company.audit_events(org_id, actor_id, owner_id, event_type, action,
    resource_ref, decision, request_id, metadata)
  VALUES (selected_org, member.id, member.id, 'governance', 'profile_registered', p_profile,
    'allow', company.request_id(), jsonb_build_object('profile', p_profile,
      'platform', p_platform));
  RETURN QUERY SELECT 'registered'::text, member.id;
END;
$$;

-- Revoke a profile and the governance token issued for it.
CREATE FUNCTION company.runtime_profile_revoke(p_org_slug text, p_profile text)
RETURNS TABLE(decision text, member_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
DECLARE
  selected_org uuid;
  live company.member_profiles%ROWTYPE;
BEGIN
  IF p_profile IS NULL OR p_profile !~ '^[a-z0-9][a-z0-9_-]{0,63}$' THEN
    RETURN QUERY SELECT 'invalid'::text, NULL::uuid; RETURN;
  END IF;
  selected_org := company.runtime_profile_org(p_org_slug);
  IF selected_org IS NULL THEN
    RETURN QUERY SELECT 'unknown_org'::text, NULL::uuid; RETURN;
  END IF;
  UPDATE company.member_profiles p SET state = 'revoked', revoked_at = now()
   WHERE p.org_id = selected_org AND p.profile = p_profile AND p.state = 'active'
   RETURNING p.* INTO live;
  IF NOT FOUND THEN
    RETURN QUERY SELECT 'not_found'::text, NULL::uuid; RETURN;
  END IF;
  UPDATE company.governance_tokens t SET state = 'revoked', revoked_at = now()
   WHERE t.org_id = selected_org AND t.profile = p_profile AND t.state = 'active';
  INSERT INTO company.audit_events(org_id, owner_id, event_type, action, resource_ref,
    decision, request_id, metadata)
  VALUES (selected_org, live.member_id, 'governance', 'profile_revoked', p_profile, 'allow',
    company.request_id(), jsonb_build_object('profile', p_profile));
  RETURN QUERY SELECT 'revoked'::text, live.member_id;
END;
$$;

-- Every profile row of the organization with the member and token facts the
-- sync and the read-back need. token_hash is the SHA-256 the API compares,
-- never a token.
CREATE FUNCTION company.runtime_profile_list(p_org_slug text)
RETURNS TABLE(org_id uuid, profile text, platform text, profile_state text, member_id uuid,
  project_user_id text, member_state text, assistant_active boolean, token_hash text,
  token_bound boolean, token_used boolean, synced_at timestamptz)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
DECLARE selected_org uuid;
BEGIN
  selected_org := company.runtime_profile_org(p_org_slug);
  IF selected_org IS NULL THEN RETURN; END IF;
  RETURN QUERY SELECT p.org_id, p.profile, p.platform, p.state, p.member_id, m.project_user_id,
      m.state,
      EXISTS (SELECT 1 FROM company.assistants a
               WHERE a.org_id = p.org_id AND a.owner_id = p.member_id AND a.state = 'active'),
      t.token_hash::text, t.member_id IS NOT DISTINCT FROM p.member_id,
      t.last_used_at IS NOT NULL, p.synced_at
    FROM company.member_profiles p
    JOIN company.members m ON m.org_id = p.org_id AND m.id = p.member_id
    LEFT JOIN company.governance_tokens t
      ON t.org_id = p.org_id AND t.profile = p.profile AND t.state = 'active'
   WHERE p.org_id = selected_org
     AND (p.state = 'active' OR NOT EXISTS (SELECT 1 FROM company.member_profiles q
            WHERE q.org_id = p.org_id AND q.profile = p.profile AND q.state = 'active'))
   ORDER BY p.profile, p.provisioned_at DESC;
END;
$$;

-- The sync records when it last wrote a live profile (counts only, no value).
CREATE FUNCTION company.runtime_profile_synced(p_org_slug text, p_profile text,
  p_written integer, p_removed integer)
RETURNS text
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
DECLARE
  selected_org uuid;
  live company.member_profiles%ROWTYPE;
BEGIN
  IF p_profile IS NULL OR p_profile !~ '^[a-z0-9][a-z0-9_-]{0,63}$'
     OR p_written IS NULL OR p_written < 0 OR p_written > 64
     OR p_removed IS NULL OR p_removed < 0 OR p_removed > 1024 THEN
    RETURN 'invalid';
  END IF;
  selected_org := company.runtime_profile_org(p_org_slug);
  IF selected_org IS NULL THEN RETURN 'unknown_org'; END IF;
  UPDATE company.member_profiles p SET synced_at = now()
   WHERE p.org_id = selected_org AND p.profile = p_profile AND p.state = 'active'
   RETURNING p.* INTO live;
  IF NOT FOUND THEN RETURN 'not_found'; END IF;
  IF p_written > 0 OR p_removed > 0 THEN
    INSERT INTO company.audit_events(org_id, owner_id, event_type, action, resource_ref,
      decision, request_id, metadata)
    VALUES (selected_org, live.member_id, 'governance', 'profile_synced', p_profile, 'allow',
      company.request_id(), jsonb_build_object('profile', p_profile,
        'written', p_written, 'removed', p_removed));
  END IF;
  RETURN 'recorded';
END;
$$;

-- 2. A member leaving 'active' revokes their profiles and member-bound tokens.
CREATE FUNCTION company.runtime_profile_member_left() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = company, pg_catalog AS $$
BEGIN
  IF OLD.state = 'active' AND NEW.state IS DISTINCT FROM 'active' THEN
    UPDATE company.member_profiles p SET state = 'revoked', revoked_at = now()
     WHERE p.org_id = NEW.org_id AND p.member_id = NEW.id AND p.state = 'active';
    UPDATE company.governance_tokens t SET state = 'revoked', revoked_at = now()
     WHERE t.org_id = NEW.org_id AND t.member_id = NEW.id AND t.state = 'active';
  END IF;
  RETURN NULL;
END;
$$;
CREATE TRIGGER members_c19_revoke_profiles AFTER UPDATE OF state ON company.members
  FOR EACH ROW EXECUTE FUNCTION company.runtime_profile_member_left();

REVOKE ALL ON FUNCTION company.runtime_profile_org(text) FROM PUBLIC;
REVOKE ALL ON FUNCTION company.runtime_profile_register(text, text, text, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION company.runtime_profile_revoke(text, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION company.runtime_profile_list(text) FROM PUBLIC;
REVOKE ALL ON FUNCTION company.runtime_profile_synced(text, text, integer, integer) FROM PUBLIC;
REVOKE ALL ON FUNCTION company.runtime_profile_member_left() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION company.runtime_profile_register(text, text, text, text)
  TO oaos_company_runtime;
GRANT EXECUTE ON FUNCTION company.runtime_profile_revoke(text, text) TO oaos_company_runtime;
GRANT EXECUTE ON FUNCTION company.runtime_profile_list(text) TO oaos_company_runtime;
GRANT EXECUTE ON FUNCTION company.runtime_profile_synced(text, text, integer, integer)
  TO oaos_company_runtime;
-- The definer reads assistants for the list (active assistant per member).
GRANT SELECT ON company.assistants TO oaos_company_definer;
CREATE POLICY assistants_definer_read ON company.assistants
  FOR SELECT TO oaos_company_definer USING (true);

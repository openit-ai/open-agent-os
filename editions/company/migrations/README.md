<!-- SPDX-License-Identifier: BUSL-1.1 -->
<!-- Company edition: see LICENSE-COMPANY at the repository root. -->
# Company migrations

`editions/company/lib/migrate.sh` applies these files. The version is the
three-digit file prefix; the recorded checksum is the SHA-256 of the file
content (the file name is not part of it). An applied file is never edited:
fixes ship as amendments (013+) whose first line is
`-- oaos-applied-with: N`, applied by every phase whose `--through` covers
base version N, through the maintenance account as the owner role.

## License

Every file in this directory is part of the Company edition and licensed
under the Business Source License 1.1 (`SPDX-License-Identifier: BUSL-1.1`,
see `LICENSE-COMPANY` at the repository root). Migrations 001-018 carry no
license header because adding one would change their recorded checksums on
installed E hosts; this README states their license. Later files (019+) and
`db-roles.sql` (applied on every run, not checksummed) carry the header.

## Renamed file

`011_console_g10_setup.sql` was `011_company_console.sql`. Its content and
checksum are unchanged, so an E that applied it under the old name keeps
verifying.

## Runtime governance (025, 026)

`025_console_code_reissue.sql` and `026_governance_api.sql` amend version 11
(`-- oaos-applied-with: 11`), so C10 and every later phase applies them.
026 adds `governance_*` SECURITY DEFINER functions; `db-definers.sql` hands
them to `oaos_company_definer` like the `console_*` functions
(docs/spec/company-service.md §11).

## Member profiles (027)

`027_member_profiles.sql` amends version 11 (`-- oaos-applied-with: 11`): the
`company.member_profiles` registry, `runtime_profile_*` SECURITY DEFINER
functions (handed to `oaos_company_definer` by `db-definers.sql`) and the
trigger that revokes a member's profiles and member-bound governance tokens
when the member leaves `active` (docs/spec/company-service.md §12).

## OAuth states and Slack events (028)

`028_oauth_slack_runtime.sql` amends version 11: `company.oauth_states`
(member consent state hashes, session-bound, 10 minutes, single use),
`company.slack_events` (dedup per event_id) and `runtime_oauth_*` /
`runtime_slack_*` SECURITY DEFINER functions; `db-definers.sql` hands every
`runtime_*` function to `oaos_company_definer` (docs/spec/company-service.md §14).

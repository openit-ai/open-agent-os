//! Fixed texts the Project installer writes or prints (`editions/project/install.sh` and
//! `native-stack.sh`). Each one is byte-for-byte the Shell text; the unit tests below compare
//! them with those files.

pub const USAGE: &str = r#"Usage: bash editions/project/install.sh [--dry-run] [--stage name[,name...]] [--status] [--yes]
                                        [--recheck] [--reverify] [--timezone Area/City] [--skip-verify] [--help]

Stages: prep, hermes, llm, telegram, wiki, harness, cron, stack, ingress, mail, team, portal, gateway, verify.
The default runs all stages in order. Completed stages are skipped on rerun,
except verify, which always runs again.
--recheck   re-run selected stages even when recorded as done (each is idempotent).
--reverify  run only the verify stage (same as --stage verify).
--dry-run   prints a plan without writing state or changing the system.
--yes       approves running the downloaded official Hermes installer.
Gate values are stored with: bash bootstrap/bin/oaos-secret-set KEY (hidden prompt; never argv).
Exit codes: 0 = selected stages complete and verify all PASS;
            2 = no failure or block, but MANUAL verify items are pending;
            3 = one or more stages blocked; 1 = error or a verify FAIL.
"#;

/// The backup script shipped by earlier Project releases (upgraded in place by cron).
pub const LEGACY_BACKUP: &str = r#"#!/usr/bin/env bash
set -Eeuo pipefail
umask 077
mkdir -p "$HOME/.oaos/backups"
target="$HOME/.oaos/backups/oaos-$(date +%Y%m%d-%H%M%S).tar.gz"
tmp=$(mktemp "$target.tmp.XXXXXX")
trap 'rm -f -- "$tmp"' EXIT
tar -czf "$tmp" -C "$HOME" .hermes data/wiki
mv -- "$tmp" "$target"
ls -1t "$HOME/.oaos/backups"/oaos-*.tar.gz 2>/dev/null | tail -n +8 | while IFS= read -r old; do rm -f -- "$old"; done
"#;

/// Line 2 of the managed backup script (`editions/project/backup.sh`).
pub const BACKUP_MARKER: &str =
    "# OAOS Project daily backup. Installed by editions/project/install.sh (cron stage) as";

pub const WIKI_INDEX: &str = r#"# Project Wiki

Purpose: keep team knowledge in a local, versioned workspace.

## Areas

- Inbox
- Projects
- People
- Resources
- Archive
"#;
pub const WIKI_README: &str = "# Project Wiki\n\nStart at [index.md](index.md). Keep private information out of public remotes.\n";
pub const WIKI_GITIGNORE: &str = ".DS_Store\n*.swp\n";

pub const SKILL_MARKER: &str = "Installed by editions/project/install.sh (team stage) from skills/outline-wiki; local edits are replaced on the next team run.\n";

pub const LOGIND: &str =
    "[Login]\nHandleLidSwitch=ignore\nHandleLidSwitchExternalPower=ignore\nIdleAction=ignore\n";

pub fn onboarding(chat: &str, note: &str) -> String {
    format!(
        r#"# OAOS Project 팀 온보딩

1. Mattermost 관리자(사람): https://{chat} 에서 팀을 만들고 멤버를 초대합니다.
2. Hermes 봇 계정(봇 전용, 시스템 관리자 아님)을 팀에 추가합니다. 허용할 멤버의 Mattermost 사용자 ID는 MATTERMOST_ALLOWED_USERS에 있습니다.
3. Outline 관리자(사람)가 먼저 https://{note} 에 가입하고(최초 계정 = 워크스페이스 관리자), 이메일 로그인을 켠 뒤 AI 에이전트 계정(봇 메일함 주소)을 멤버·편집자로 초대합니다.
4. AI 에이전트 계정으로 로그인해 Settings → API Keys에서 발급한 토큰이 OUTLINE_API_TOKEN입니다. 에이전트가 만드는 문서는 이 계정 명의로 남습니다.
5. 허용 계정과 비허용 계정의 채팅 동작을 각각 확인합니다.
6. 봇 메일함의 송신·수신을 확인합니다.

자세한 절차는 editions/project/README.md의 "G7·G8 — 봇 계정 원칙"을 따릅니다.
"#
    )
}

pub fn himalaya_config(address: &str, imap: &str, smtp: &str, env_file: &str) -> String {
    format!(
        r#"# OAOS Project managed Himalaya account (the password is read from the Hermes .env).
[accounts.oaos-bot]
default = true
email = "{address}"
display-name = "OAOS Bot"
backend.type = "imap"
backend.host = "{imap}"
backend.port = 993
backend.encryption.type = "tls"
backend.login = "{address}"
backend.auth.type = "password"
backend.auth.cmd = "sed -n 's/^OAOS_MAIL_PASSWORD=//p' {env_file}"
message.send.backend.type = "smtp"
message.send.backend.host = "{smtp}"
message.send.backend.port = 587
message.send.backend.encryption.type = "start-tls"
message.send.backend.login = "{address}"
message.send.backend.auth.type = "password"
message.send.backend.auth.cmd = "sed -n 's/^OAOS_MAIL_PASSWORD=//p' {env_file}"
"#
    )
}

/// The role and database script `native_postgres` feeds to psql on stdin.
pub fn postgres_sql(mm: &str, outline: &str) -> String {
    format!(
        r#"SELECT 'CREATE ROLE mattermost LOGIN' WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='mattermost') \gexec
SELECT 'CREATE ROLE outline LOGIN' WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='outline') \gexec
ALTER ROLE mattermost WITH PASSWORD '{mm}';
ALTER ROLE outline WITH PASSWORD '{outline}';
SELECT 'CREATE DATABASE mattermost OWNER mattermost' WHERE NOT EXISTS (SELECT 1 FROM pg_database WHERE datname='mattermost') \gexec
SELECT 'CREATE DATABASE outline OWNER outline' WHERE NOT EXISTS (SELECT 1 FROM pg_database WHERE datname='outline') \gexec
"#
    )
}

/// `native_redis`: pins Redis to loopback (run as root by python3 on stdin).
pub const REDIS_PY: &str = r#"import os, pathlib, re, tempfile
path = pathlib.Path('/etc/redis/redis.conf')
old = path.read_text()
lines = [line for line in old.splitlines() if not re.match(r'^\s*(?:bind|protected-mode)\s+', line)]
new = 'bind 127.0.0.1\nprotected-mode yes\n' + '\n'.join(lines) + '\n'
if old == new:
    print('unchanged')
else:
    mode = path.stat()
    with tempfile.NamedTemporaryFile(mode='w', dir=path.parent, prefix='.redis-oaos-', delete=False) as tmp:
        tmp.write(new)
        os.fchmod(tmp.fileno(), mode.st_mode & 0o777)
        os.fchown(tmp.fileno(), mode.st_uid, mode.st_gid)
        name = tmp.name
    os.replace(name, path)
    print('changed')
"#;

/// `native_mattermost`: the managed keys of config.json (run as root by python3 on stdin).
pub const MATTERMOST_PY: &str = r#"import json, os, pathlib, tempfile, sys
env_path, path = map(pathlib.Path, sys.argv[1:])
values = dict(line.split('=', 1) for line in env_path.read_text().splitlines() if '=' in line)
if path.exists():
    current = json.loads(path.read_text())
else:
    current = json.loads(path.with_name('config.defaults.json').read_text())
updated = json.loads(json.dumps(current))
updated['SqlSettings']['DriverName'] = 'postgres'
updated['SqlSettings']['DataSource'] = 'postgres://mattermost:' + values['MM_DB_PASSWORD'] + '@127.0.0.1:5432/mattermost?sslmode=disable&connect_timeout=10'
updated['ServiceSettings']['SiteURL'] = 'https://' + values['CHAT_DOMAIN']
updated['ServiceSettings']['ListenAddress'] = '127.0.0.1:8065'
updated['ServiceSettings']['EnableLocalMode'] = True
updated['FileSettings']['DriverName'] = 'local'
updated['FileSettings']['Directory'] = '/opt/mattermost/data'
if updated == current:
    print('unchanged')
else:
    with tempfile.NamedTemporaryFile(mode='w', dir=path.parent, prefix='.config-oaos-', delete=False) as tmp:
        os.fchmod(tmp.fileno(), 0o600)
        os.fchown(tmp.fileno(), __import__('pwd').getpwnam('mattermost').pw_uid, __import__('grp').getgrnam('mattermost').gr_gid)
        json.dump(updated, tmp, indent=2)
        tmp.write('\n')
        name = tmp.name
    os.replace(name, path)
    print('changed')
"#;

#[cfg(test)]
mod tests {
    use super::*;

    const INSTALL: &str = include_str!("../../../../editions/project/install.sh");
    const NATIVE: &str = include_str!("../../../../editions/project/native-stack.sh");

    #[test]
    fn texts_match_the_shell_installer() {
        assert!(INSTALL.contains(&format!("usage() {{\n  cat <<'EOF'\n{USAGE}EOF\n}}")));
        assert!(INSTALL.contains(&format!(
            "legacy_backup_script() {{\n  cat <<'EOF'\n{LEGACY_BACKUP}EOF\n}}"
        )));
        assert!(INSTALL.contains(&format!("<<'EOF'\n{WIKI_INDEX}EOF\n")));
        assert!(INSTALL.contains("printf '# Project Wiki\\n\\nStart at [index.md](index.md). Keep private information out of public remotes.\\n' > \"$wiki/README.md\""));
        assert!(INSTALL.contains("printf '.DS_Store\\n*.swp\\n' > \"$wiki/.gitignore\""));
        assert!(INSTALL.contains(&format!(
            "printf '{}' > \"$staged/.oaos-managed\"",
            SKILL_MARKER.trim_end().to_owned() + "\\n"
        )));
        assert!(INSTALL.contains(&format!("printf '{}' |", LOGIND.replace('\n', "\\n"))));
        assert!(INSTALL.contains(&format!("{BACKUP_MARKER}' ]]")));
        assert!(
            include_str!("../../../../editions/project/backup.sh")
                .lines()
                .nth(1)
                == Some(BACKUP_MARKER)
        );
        let onboarding = onboarding("$1", "$2");
        assert!(INSTALL.contains(&format!("<<EOF2\n{onboarding}EOF2\n")));
        let himalaya = himalaya_config("$1", "$2", "$3", "$env_file");
        assert!(INSTALL.contains(&format!("cat <<EOF2\n{himalaya}EOF2\n")));
    }

    #[test]
    fn texts_match_the_native_stack() {
        assert!(NATIVE.contains(&format!("<<'PY'\n{REDIS_PY}PY\n")));
        assert!(NATIVE.contains(&format!("<<'PY'\n{MATTERMOST_PY}PY\n")));
        let sql = postgres_sql("$mm_password", "$outline_password");
        assert!(NATIVE.contains(&format!("<<SQL || {{\n{sql}SQL\n")));
    }
}

//! Fixed texts the Personal installer writes or prints. Each one is byte-for-byte the text of
//! `editions/personal/install.sh`; the unit test below compares them with that file.

pub const USAGE: &str = "Usage: bash editions/personal/install.sh [--dry-run] [--stage name[,name...]] [--status] [--yes]
                                         [--recheck] [--reverify] [--timezone Area/City] [--skip-verify] [--help]

Stages: prep, hermes, llm, telegram, gateway, wiki, harness, cron, mail, verify.
The default runs all stages in order. Completed stages are skipped on rerun,
except verify, which always runs again.
mail is the optional G5 personal mailbox: it is recorded as SKIP (not_selected)
until OAOS_PERSONAL_MAIL_ADDRESS is stored, and then logs in over IMAP and SMTP.
--recheck   re-run selected stages even when recorded as done (each is idempotent).
--reverify  run only the verify stage (same as --stage verify).
--dry-run   prints a plan without writing state or changing the system.
--yes       approves running the downloaded official Hermes installer; pass it only
            after the user has approved that choice gate.
Secrets are stored with: bash bootstrap/bin/oaos-secret-set KEY (hidden prompt; never argv).
Exit codes: 0 = selected stages complete and verify all PASS;
            2 = no failure or block, but MANUAL verify items are pending;
            3 = one or more stages blocked; 1 = error or a verify FAIL.
";

pub const PRE_COMMIT: &str = r##"#!/usr/bin/env bash
# OAOS: block commits that add secret-like values. Keep patterns in sync with
# bootstrap/lib/common.sh redact. Bypass only after review: git commit --no-verify.
set -euo pipefail
# Capture first: under pipefail "| grep -q" can lose a match when grep exits early.
added=$(git diff --cached -U0 --no-color | grep -E '^\+' | grep -Ev '^\+\+\+ ' || true)
if grep -Eiq '(sk-|ghp_|nous_|AIza|xoxb-|AKIA|vck_)[A-Za-z0-9_-]{8,}|[0-9]{8,10}:[A-Za-z0-9_-]{35,}|Bearer[[:space:]]+[A-Za-z0-9._~+/=-]{8,}|(api[_-]?key|token|secret|password)["'"'"']?[[:space:]]*[:=][[:space:]]*["'"'"']?[^[:space:]"'"'"']{8,}' <<< "$added"; then
  printf 'BLOCKED: staged changes contain a secret-like value; remove it before committing.\n' >&2
  exit 1
fi
"##;

pub const POST_COMMIT: &str = r##"#!/usr/bin/env bash
# OAOS: keep the local relay (git config oaos.relayRemote) current after every commit,
# so other machines and verify see the agent's wiki edits without waiting for the daily
# backup. Best effort: a failed push never fails the commit; the daily backup retries.
remote=$(git config --get oaos.relayRemote 2>/dev/null) || exit 0
branch=$(git symbolic-ref --short -q HEAD) || exit 0
git push -q "$remote" "$branch" >/dev/null 2>&1 || true
exit 0
"##;

pub const WIKI_INDEX: &str = "# Personal Wiki

Purpose: keep personal knowledge in a local, versioned workspace.

## Areas

- Inbox
- Projects
- People
- Resources
- Archive
";

pub const WIKI_README: &str = "# Personal Wiki\n\nStart at [index.md](index.md). Keep private information out of public remotes.\n";
pub const WIKI_GITIGNORE: &str = ".DS_Store\n*.swp\n";

/// The body of the daily backup after its variable lines (`write_backup_script_base`).
pub const BACKUP_BODY: &str = r##"backup_dir="$HOME/.oaos/backups"
mkdir -p "$backup_dir"
case $(uname -s) in MINGW*|MSYS*|CYGWIN*) ;; *) chmod 700 "$backup_dir" ;; esac
target="$backup_dir/oaos-$(date +%Y%m%d-%H%M%S).tar.gz"
tmp=$(mktemp "$target.tmp.XXXXXX")
trap 'rm -f -- "$tmp"' EXIT
tar -czf "$tmp" -C "$hermes_parent" "$hermes_leaf" -C "$wiki_parent" "$wiki_leaf"
chmod 600 "$tmp"
mv -- "$tmp" "$target"
case $(uname -s) in MINGW*|MSYS*|CYGWIN*) backup_dir=$(cygpath -w "$backup_dir") ;; esac
"$python" - "$backup_dir" <<'PY'
import pathlib, sys
root = pathlib.Path(sys.argv[1])
files = sorted(root.glob('oaos-*.tar.gz'), key=lambda p: p.stat().st_mtime, reverse=True)
for path in files[7:]:
    path.unlink()
PY
"##;

/// The relay push appended by `write_backup_script`.
pub const BACKUP_RELAY: &str = r##"branch=$(git -C "$wiki_git" symbolic-ref --short HEAD)
git -C "$wiki_git" push -q "$relay_git" "HEAD:refs/heads/$branch"
"##;

/// The watchdog's last lines (`write_watchdog_script`).
pub const WATCHDOG_BODY: &str = r##"status=$("$hermes" gateway status 2>/dev/null | tr -d '\r' || true)
if platform_gateway_status_text_running "$status"; then
  exit 0
fi
"$hermes" gateway start
"##;

pub const HIMALAYA_MARKER: &str = "# OAOS Personal managed Himalaya account";
pub const PASSWORD_MARKER: &str = "OAOS Personal G5 password command";

#[cfg(test)]
mod tests {
    use super::*;

    const SHELL: &str = include_str!("../../../../editions/personal/install.sh");

    /// Text from the line after the one where `after` ends up to the closing `TAG` line.
    fn heredoc(after: &str, tag: &str) -> String {
        let start = SHELL.find(after).expect("anchor present") + after.len();
        let rest = &SHELL[start..];
        let body = &rest[rest.find('\n').expect("newline") + 1..];
        let end = body.find(&format!("\n{tag}\n")).expect("closing tag");
        format!("{}\n", &body[..end])
    }

    #[test]
    fn texts_match_the_shell_installer() {
        assert_eq!(heredoc("usage() {\n  cat <<'EOF'", "EOF"), USAGE);
        assert_eq!(
            heredoc("install_oaos_hook \"$1\" pre-commit <<'HOOK'", "HOOK"),
            PRE_COMMIT
        );
        assert_eq!(
            heredoc("install_oaos_hook \"$1\" post-commit <<'HOOK'", "HOOK"),
            POST_COMMIT
        );
        assert_eq!(
            heredoc("cat > \"$wiki/index.md\" <<'EOF'", "EOF"),
            WIKI_INDEX
        );
        let base = heredoc(
            "\"$(basename \"$wiki\")\" \"$python\"\n  cat <<'EOF'",
            "EOF",
        );
        assert_eq!(base, BACKUP_BODY);
        assert_eq!(
            heredoc(
                "\"$(oaos_native_path \"$(platform_path relay)\")\"\n  cat <<'EOF'",
                "EOF"
            ),
            BACKUP_RELAY
        );
        assert_eq!(
            heredoc(
                "declare -f platform_gateway_status_text_running\n  cat <<'EOF'",
                "EOF"
            ),
            WATCHDOG_BODY
        );
        assert!(SHELL.contains(
            r"printf '# Personal Wiki\n\nStart at [index.md](index.md). Keep private information out of public remotes.\n'"
        ));
        assert!(SHELL.contains(r"printf '.DS_Store\n*.swp\n'"));
        assert!(SHELL.contains(&format!("personal_himalaya_marker='{HIMALAYA_MARKER}'")));
        assert!(SHELL.contains(&format!("'{PASSWORD_MARKER}' 700")));
    }
}

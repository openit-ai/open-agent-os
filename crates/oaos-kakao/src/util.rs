//! Small shared helpers: clock, paths, the relay key, the Kakao room id and Korean particles.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const KAKAO_PACKAGE: &str = "com.kakao.talk";
pub const DEFAULT_PORT: u16 = 18773;
pub const DEFAULT_AGENT_NAME: &str = "AI에이전트";

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

pub fn now_s() -> i64 {
    now_ms() / 1000
}

pub fn now_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[usize::from(b >> 4)] as char);
        out.push(DIGITS[usize::from(b & 15)] as char);
    }
    out
}

/// 16 random bytes as 32 hex characters (UUID4 layout, like Python's `uuid4().hex`).
pub fn random_hex32() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(hex(&bytes))
}

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

/// The Hermes home of the agent that runs this program (`$HERMES_HOME`, default `~/.hermes`).
pub fn hermes_home() -> PathBuf {
    match std::env::var_os("HERMES_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home().join(".hermes"),
    }
}

pub fn state_dir() -> PathBuf {
    home().join(".hermes").join("state")
}

pub fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub fn env_path(name: &str, default: PathBuf) -> PathBuf {
    match std::env::var_os(name) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => default,
    }
}

/// The relay key: `KAKAO_RELAY_KEY`, else the same name in the Hermes `.env` (the single source,
/// read with the rules Hermes itself applies — `oaos-env`).
pub fn load_relay_key() -> Option<String> {
    env_nonempty("KAKAO_RELAY_KEY").or_else(|| {
        oaos_env::read_env(&hermes_home().join(".env"))
            .remove("KAKAO_RELAY_KEY")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

/// Kakao room id: in the notification key `0|com.kakao.talk|<id>|<tag>|<uid>` the digits after
/// the last `_` of the tag (`447725480_484698782885662` → `484698782885662`).
///
/// Group notifications can carry the last speaker's name as the room name, so rooms are told
/// apart by this id and never by name.
pub fn chat_id_of(key: &str) -> Option<String> {
    let parts: Vec<&str> = key.split('|').collect();
    if parts.len() >= 4 && parts[1] == KAKAO_PACKAGE {
        let tail = parts[3].rsplit('_').next().unwrap_or("");
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            return Some(tail.to_string());
        }
    }
    None
}

/// The name of the Hermes agent running this program; never a fixed value.
///
/// Order: `KAKAO_AGENT_NAME`, then `이름은 'X'` in `$HERMES_HOME/SOUL.md` (first 2000 characters),
/// then `AI에이전트`.
pub fn agent_name() -> String {
    if let Some(name) = env_nonempty("KAKAO_AGENT_NAME") {
        return name;
    }
    let soul = std::fs::read_to_string(hermes_home().join("SOUL.md")).unwrap_or_default();
    let head: String = soul.chars().take(2000).collect();
    name_in_soul(&head).unwrap_or_else(|| DEFAULT_AGENT_NAME.to_string())
}

pub fn name_in_soul(head: &str) -> Option<String> {
    const OPEN: [char; 5] = ['\'', '"', '‘', '“', '「'];
    const STOP: [char; 9] = ['\'', '"', '’', '”', '」', '(', ')', ',', '.'];
    let mut search = head;
    while let Some(at) = search.find("이름은") {
        let rest = search[at + "이름은".len()..].trim_start();
        let rest = rest.strip_prefix(OPEN).unwrap_or(rest);
        let name: String = rest
            .chars()
            .take_while(|c| !c.is_whitespace() && !STOP.contains(c))
            .collect();
        if !name.is_empty() {
            return Some(name);
        }
        search = &search[at + "이름은".len()..];
    }
    None
}

/// Attaches the particle that fits the final consonant: `josa("코코","을","를")` → `코코를`.
/// For `으로/로` a final ㄹ also takes `로`.
pub fn josa(word: &str, with_final: &str, without_final: &str) -> String {
    let mut last_final = 0;
    if let Some(last) = word.chars().last()
        && ('가'..='힣').contains(&last)
    {
        last_final = (u32::from(last) - 0xAC00) % 28;
    }
    if with_final == "으로" && last_final == 8 {
        last_final = 0;
    }
    format!(
        "{word}{}",
        if last_final != 0 {
            with_final
        } else {
            without_final
        }
    )
}

/// Room label: participant names except the agent, sorted, joined with `·`.
pub fn room_label<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let mut names: Vec<&str> = names.into_iter().filter(|n| !n.is_empty()).collect();
    names.sort_unstable();
    names.dedup();
    names.join("·")
}

/// `사진을 보냈습니다.` / `사진 3장을 보냈습니다` → number of photos announced.
pub fn photo_count(body: &str) -> Option<u32> {
    let rest = body.strip_prefix("사진")?;
    let rest = rest
        .strip_suffix("을 보냈습니다.")
        .or_else(|| rest.strip_suffix("을 보냈습니다"))?;
    if rest.is_empty() {
        return Some(1);
    }
    let digits = rest.strip_prefix(' ')?.strip_suffix('장')?;
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(digits.parse().unwrap_or(u32::MAX))
}

/// Civil date and time in KST (UTC+9) from epoch milliseconds: (year, month, day, hour, minute, second).
pub fn kst(ms: i64) -> (i64, u32, u32, u32, u32, u32) {
    let secs = ms.div_euclid(1000) + 9 * 3600;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let narrow = |v: i64| u32::try_from(v).unwrap_or(0);
    (
        year,
        narrow(month),
        narrow(day),
        narrow(rem / 3600),
        narrow(rem % 3600 / 60),
        narrow(rem % 60),
    )
}

/// Epoch milliseconds of a KST civil time.
pub fn kst_to_ms(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    (days * 86400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second) - 9 * 3600)
        * 1000
}

/// Writes a private file atomically (temporary file in the same directory, then rename).
pub fn write_private(path: &Path, contents: &[u8], sync: bool) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("new");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)?;
    file.write_all(contents)?;
    if sync {
        file.sync_all()?;
    }
    drop(file);
    std::fs::rename(&tmp, path)?;
    if sync && let Some(parent) = path.parent() {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_id_rules() {
        assert_eq!(
            chat_id_of("0|com.kakao.talk|2|447725480_484698782885662|10346").as_deref(),
            Some("484698782885662")
        );
        assert_eq!(
            chat_id_of("0|com.kakao.talk|2|484707922009907|1").as_deref(),
            Some("484707922009907")
        );
        for key in [
            "k-selftest",
            "0|other.app|2|123|1",
            "0|com.kakao.talk|2|abc|1",
            "0|com.kakao.talk|2",
            "0|com.kakao.talk|2||1",
            "",
        ] {
            assert_eq!(chat_id_of(key), None, "{key}");
        }
    }

    #[test]
    fn josa_follows_the_final_consonant() {
        assert_eq!(josa("코코", "을", "를"), "코코를");
        assert_eq!(josa("민준", "을", "를"), "민준을");
        assert_eq!(josa("코코", "으로", "로"), "코코로");
        assert_eq!(josa("민준", "으로", "로"), "민준으로");
        assert_eq!(josa("하늘", "으로", "로"), "하늘로");
        assert_eq!(josa("Agent", "이", "가"), "Agent가");
        assert_eq!(josa("", "이", "가"), "가");
    }

    #[test]
    fn soul_name() {
        assert_eq!(
            name_in_soul("당신의 이름은 '코코'입니다.").as_deref(),
            Some("코코")
        );
        assert_eq!(name_in_soul("이름은 “루나”(Luna)").as_deref(), Some("루나"));
        assert_eq!(name_in_soul("이름은 모모, 그리고").as_deref(), Some("모모"));
        assert_eq!(name_in_soul("이름은\n「하루」").as_deref(), Some("하루"));
        assert_eq!(name_in_soul("이름이 없다"), None);
    }

    #[test]
    fn photo_announcements() {
        assert_eq!(photo_count("사진을 보냈습니다."), Some(1));
        assert_eq!(photo_count("사진을 보냈습니다"), Some(1));
        assert_eq!(photo_count("사진 12장을 보냈습니다."), Some(12));
        for body in [
            "사진 장을 보냈습니다.",
            "사진  3장을 보냈습니다.",
            "사진을 보냈습니다. 봐",
            "동영상을 보냈습니다.",
        ] {
            assert_eq!(photo_count(body), None, "{body}");
        }
    }

    #[test]
    fn kst_round_trip() {
        // 2026-11-17 14:30:05 KST
        let ms = kst_to_ms(2026, 11, 17, 14, 30, 5);
        assert_eq!(ms, 1_794_893_405_000);
        assert_eq!(kst(ms), (2026, 11, 17, 14, 30, 5));
        assert_eq!(kst(0), (1970, 1, 1, 9, 0, 0));
        assert_eq!(kst(kst_to_ms(2024, 2, 29, 0, 0, 0)), (2024, 2, 29, 0, 0, 0));
        assert_eq!(
            kst(kst_to_ms(2025, 12, 31, 23, 59, 59) + 1000),
            (2026, 1, 1, 0, 0, 0)
        );
    }

    #[test]
    fn room_labels_are_sorted() {
        assert_eq!(room_label(["하준", "이서연", "", "하준"]), "이서연·하준");
    }
}

//! Verify judging engine (docs/spec/oaos-cli.md C-80..C-85): one copy for every verifier.
//! The Shell verifiers run the checks and pass rows on standard input as
//! `check<TAB>status<TAB>evidence`; this prints the table or JSON and returns the exit code.
//! Output is byte-compatible with the former Shell `printf` table and Python `json.dumps`.

use crate::secrets;

pub const STATUSES: [&str; 4] = ["PASS", "FAIL", "MANUAL", "SKIP"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub check: String,
    pub status: String,
    pub evidence: String,
}

/// Parse rows; a malformed row or an unknown status is an error (the verifier is broken).
pub fn parse(input: &str) -> Result<Vec<Row>, String> {
    let mut rows = Vec::new();
    for (n, line) in input.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let (Some(check), Some(status)) = (parts.next(), parts.next()) else {
            return Err(format!(
                "row {}: expected check<TAB>status<TAB>evidence",
                n + 1
            ));
        };
        if !STATUSES.contains(&status) {
            return Err(format!("row {}: unknown status {status:?}", n + 1));
        }
        rows.push(Row {
            check: check.to_owned(),
            status: status.to_owned(),
            // Defense in depth (C-80): evidence never carries a secret-like value.
            evidence: secrets::redact(parts.next().unwrap_or("")),
        });
    }
    Ok(rows)
}

/// Count per status in the order PASS, FAIL, MANUAL, SKIP.
pub fn summary(rows: &[Row]) -> [usize; 4] {
    let mut counts = [0; 4];
    for row in rows {
        if let Some(i) = STATUSES.iter().position(|s| *s == row.status) {
            counts[i] += 1;
        }
    }
    counts
}

/// C-83: any FAIL → 1, else any MANUAL → 2, else 0.
pub fn exit_code(rows: &[Row]) -> i32 {
    let [_, fail, manual, _] = summary(rows);
    if fail > 0 {
        1
    } else if manual > 0 {
        2
    } else {
        0
    }
}

/// C-85: the table (`%-3s %-22s %-7s %s`), summary line and the MANUAL pending hint.
pub fn table(rows: &[Row]) -> String {
    let mut out = format!(
        "{:<3} {:<22} {:<7} {}\n",
        "#", "CHECK", "RESULT", "EVIDENCE"
    );
    for (i, row) in rows.iter().enumerate() {
        out.push_str(&format!(
            "{:<3} {:<22} {:<7} {}\n",
            i + 1,
            row.check,
            row.status,
            row.evidence
        ));
    }
    let [pass, fail, manual, skip] = summary(rows);
    out.push_str(&format!(
        "Summary: PASS={pass} FAIL={fail} MANUAL={manual} SKIP={skip}\n"
    ));
    if fail == 0 && manual > 0 {
        out.push_str(&format!(
            "MANUAL pending: {manual} check(s) need human evidence; installation is not complete until they pass.\n"
        ));
    }
    out
}

fn js(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into())
}

/// C-84: `{"checks": [...], "summary": {...}}` with Python `json.dumps` spacing.
pub fn json(rows: &[Row]) -> String {
    let checks: Vec<String> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            format!(
                "{{\"number\": {}, \"check\": {}, \"status\": {}, \"evidence\": {}}}",
                i + 1,
                js(&r.check),
                js(&r.status),
                js(&r.evidence)
            )
        })
        .collect();
    let [pass, fail, manual, skip] = summary(rows);
    format!(
        "{{\"checks\": [{}], \"summary\": {{\"PASS\": {pass}, \"FAIL\": {fail}, \"MANUAL\": {manual}, \"SKIP\": {skip}}}}}\n",
        checks.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &str) -> Vec<Row> {
        parse(text).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn exit_codes() {
        assert_eq!(exit_code(&rows("a\tPASS\tok\nb\tSKIP\t-\n")), 0);
        assert_eq!(exit_code(&rows("a\tPASS\tok\nb\tMANUAL\twait\n")), 2);
        assert_eq!(exit_code(&rows("a\tMANUAL\tw\nb\tFAIL\tbad\n")), 1);
        assert_eq!(exit_code(&[]), 0);
    }

    #[test]
    fn rejects_bad_rows_and_redacts_evidence() {
        assert!(parse("a\tOK\tx\n").is_err());
        assert!(parse("just-one-field\n").is_err());
        let r = rows("t\tFAIL\ttoken=abcdefghij leaked\n");
        assert_eq!(r[0].evidence, "token=[REDACTED] leaked");
    }

    #[test]
    fn table_and_json_shapes() {
        let r = rows("Hermes health\tPASS\tdoctor ok\nReboot survival\tMANUAL\tsay \"hi\"\n");
        let t = table(&r);
        assert!(t.starts_with("#   CHECK                  RESULT  EVIDENCE\n1   Hermes health          PASS    doctor ok\n"));
        assert!(t.contains("Summary: PASS=1 FAIL=0 MANUAL=1 SKIP=0\nMANUAL pending: 1 check(s)"));
        assert_eq!(
            json(&r),
            "{\"checks\": [{\"number\": 1, \"check\": \"Hermes health\", \"status\": \"PASS\", \"evidence\": \"doctor ok\"}, {\"number\": 2, \"check\": \"Reboot survival\", \"status\": \"MANUAL\", \"evidence\": \"say \\\"hi\\\"\"}], \"summary\": {\"PASS\": 1, \"FAIL\": 0, \"MANUAL\": 1, \"SKIP\": 0}}\n"
        );
    }
}

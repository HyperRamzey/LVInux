//! Rule #1, statically: the repository only ever contains small text files
//! that we wrote. See docs/asset-policy.md.
//!
//! This is an allowlist, not a blocklist: a file passes only if its name is
//! on the list, it is not too big, it is text, and it does not smuggle data
//! inside text (long hex/base64 runs, or short ones that add up).
//!
//! Data is caught per run and per file. A per-run limit refuses one long
//! literal or one long run; a whole-file budget refuses the same payload
//! split into many short pieces, whatever separators, comments, parentheses
//! or extra arrays the split uses. Each was bypassed without the other in the
//! 2026-12-10 review.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

// (The two largest files of source are the translator's lowering, `crates/lvinux-shader/src/emit/lower.rs`,
// 688 KiB, and `crates/lvinux-gpu/src/host.rs`, 593 KiB, on 2026-11-29; the first grew from 570 to
// 688 KiB in four days.)
const MAX_FILE_SIZE: usize = 1024 * 1024;
const MAX_ENCODED_RUN: usize = 512;
/// Most bytes `\xNN` escapes may decode to across a whole file: splitting
/// the same bytes into many short literals keeps every per-run check quiet.
const MAX_ESCAPED_BYTES: usize = 1024;
/// Most bytes base64-shaped literals may decode to across a whole file: runs of
/// [`BASE64_RUN_MIN`] characters or more anywhere, plus short quoted literals
/// ([`quoted_short_byte_count_kind`]).
const MAX_BASE64_BYTES: usize = 1024;
/// Shortest run counted as payload regardless of quoting. A run of only hex
/// digits is a hash (a repository lockfile's checksums are 64 characters), not
/// payload. Shorter runs count only when they are the whole content of a
/// string literal.
const BASE64_RUN_MIN: usize = 64;
/// Most digits one run of decimal, binary (`0b`) or octal (`0o`) literals may
/// hold. Such a run is a numeric initializer array
/// (`[u8; 4096] = [77, 90, ...]`), the decimal form of `xxd -i`. Separators
/// are commas, semicolons, whitespace, backslashes and a sign, a comment is
/// padding, and a parenthesised single literal (`(77)`) is punctuation around
/// one value:
/// none of them breaks a run, because each was used on 2026-12-10 to split an
/// array and charge only a handful of digits at a time. A Markdown prose span
/// is skipped as well, so a documentation list of 1,030 digits is not an
/// array; the digits of a code literal still count. The tree's largest is the
/// 706-digit coefficient table in `lvinux-formats/src/xma/tables.rs`, which
/// stays legal; 4,096 bytes written in decimal are about 10,000 digits. `0x`
/// literals are left to [`longest_hex_literal_run`], whose 512-digit limit is
/// tighter and which `frame_users.rs` already waives.
const MAX_NUMERIC_RUN: usize = 1024;
/// Most digits all payload-scale numeric runs may hold across one file: the
/// total gives away what splitting into many sub-[`MAX_NUMERIC_RUN`] arrays
/// hides. A run shorter than [`NUMERIC_TOTAL_FLOOR`] digits is an ordinary
/// table row, not a payload chunk, and does not count; the four-array reviewer
/// fixture (four ~770-digit runs) is 3,082. The tree's total is 706 (the one
/// long run in `xma/tables.rs`), so 1,024 stays green with margin.
const MAX_NUMERIC_TOTAL: usize = 1024;
/// Shortest numeric run the whole-file total counts: 503 digits, one digit
/// above the tree's second-largest run. The 2026-12-11 review split 3.5 KB of
/// decimal payload into 21 runs of 511 digits, each just under the old 512
/// floor. The measured tree runs of 256 digits or more are 354, 441, 500, 502
/// and 706, all in the coefficient table `lvinux-formats/src/xma/tables.rs`;
/// 503 counts only the 706 (total 706, under the 1,024 budget) while every
/// run of 503..=511 digits now adds up, which is what refuses the split.
const NUMERIC_TOTAL_FLOOR: usize = 503;
/// Most bytes of code that may separate two letter-only literal chunks and
/// still make them one group. Whitespace and comment text do not count: a
/// comment is not code, and padding with either was the shape that hid a split
/// (4,096 letters as 32-character consts, each followed by a long pad comment,
/// charged nothing on 2026-12-10). What is left is the punctuation a split
/// actually uses: `", "` in a literal list (quotes and comma),
/// `".to_string(), "`, `";\nconst NEXT: &str = "`. Grouping every letter
/// literal in a file charged unrelated names (host.rs reached 2,106 base64
/// bytes); a 32-byte limit over punctuation keeps names spread through a file
/// apart while every measured split shape groups. Identifier text counts as
/// code in this pass; the second pass in [`group_letter_runs`] treats it as
/// padding, but only for chunks of [`PAYLOAD_LETTER_MIN`] characters or more.
const MAX_LITERAL_GAP: usize = 32;
/// Most bytes all-hex string runs may decode to across a whole file. Runs of 64
/// characters or more count, because a payload split into 64- or 512-character
/// literals hides from every per-run check; short quoted literals count too
/// ([`quoted_short_byte_count_kind`]), because splitting into 63-character (or
/// shorter) literals hid from this budget as well. The one 64-character
/// exception is a repository lockfile's `checksum =` value.
const MAX_HEX_BYTES: usize = 1024;
/// Most bytes all `0x` code literals may decode to across one file, counted
/// over runs of [`ZERO_X_TOTAL_FLOOR`]..=[`MAX_ENCODED_RUN`] hex digits. Each
/// run in that band is legal on its own; sixteen 256-byte arrays, each split
/// at exactly the per-run limit, are 4,096 bytes and carried a whole file
/// (2026-12-10), and 133 arrays of 31 bytes sat under the old 64-digit floor
/// (2026-12-11). Runs longer than the per-run limit are [`Check::HexRun`]'s
/// per-run business and are not counted twice, so the generated
/// `frame_users.rs` (one 2,022-digit run, waived) totals zero here. Only
/// `0x` digits count; a `\xNN` escape is [`MAX_ESCAPED_BYTES`]'s, and its
/// presence no longer clears the `0x` digits around it. Measured on
/// 2026-12-11, the tree's largest total is 728 bytes
/// (`lvinux-shader/src/emit/mod.rs`, 45 short runs of 32 to 48 digits);
/// `lvinux-shader/src/emit/container.rs` totals 288, its 512-digit run plus
/// small constants.
const MAX_HEX_LITERAL_BYTES: usize = 1024;
/// Shortest `0x`-bearing literal run the whole-file total counts: 32 hex
/// digits, 16 bytes. Below it a run is an ordinary constant; at 31 bytes a
/// run is payload-scale, and 133 of them hid 4,123 bytes under the old
/// 64-digit floor (2026-12-11).
const ZERO_X_TOTAL_FLOOR: usize = 32;
/// Shortest all-hex payload run the whole-file hex total counts, anywhere in
/// the file and whether quoted or bare: 32 characters, 16 bytes. The old
/// floor was [`BASE64_RUN_MIN`], which let 130 bare 63-character hex lines
/// carry 4,095 bytes (2026-12-11). Short literal runs below this length are
/// [`quoted_short_byte_count_kind`]'s to count, so each byte is charged once.
const HEX_TEXT_RUN_FLOOR: usize = 32;
/// Shortest literal line made only of base64url characters that counts when
/// it contains `_` but no `-`: 32 characters. `_` alone cannot mark a short
/// run (`s_add_u32` and `IID_...` are identifiers), but a quoted line of 32
/// characters or more with an underscore is payload-scale: 640 lines of 62
/// `A`s and an `_` carried 30,240 bytes (2026-12-11).
const SHORT_B64URL_FLOOR: usize = 32;
/// Longest failing group at the end of a separated-payload line that is read
/// as a chunked literal's remainder (`weY=` is three characters plus padding).
/// A longer group that fails the digit-and-letter test is payload, not a
/// remainder: 25 lines of a 63-letter group beside `a1 b1` hid 1,575 letters
/// behind the one-failure allowance (2026-12-11).
const SEPARATED_REMAINDER_MAX: usize = 8;
/// Consecutive digit-bearing groups shorter than [`BARE_B64_GROUP_MIN`] that
/// are payload-scale as a run when they carry [`SEPARATED_PAYLOAD_MIN`]
/// characters: 100 31-character groups decoded to 46,000 bytes in 20 lines and
/// were freed while only groups of the bare floor counted (2026-12-11 r17).
/// The run ends at any word, so three identifiers of 17, 23 and 31 characters
/// with two short words stay free.
const SUB32_RUN_GROUPS: usize = 2;
/// Least qualifying payload characters a separated line must hold when it has
/// more than one short failing token: 64, one whole-file base64 run. Below it
/// a line holding two digit-bearing names (`Retry adapter3 after error2`) is
/// ordinary text, not a split payload. A payload-scale block is either at
/// least two groups of [`BARE_B64_GROUP_MIN`] characters or more, or a run of
/// [`SUB32_RUN_GROUPS`] consecutive shorter groups (100 31-character groups
/// charged zero while only the floor counted, 2026-12-11 r17); three
/// identifiers of 17, 23 and 33 characters reached the old floor and were
/// charged 54 bytes (2026-12-11 r16). The groups must also dominate the line's
/// other payload text (see [`separated_payload_groups`]), so a sentence's
/// words outweigh its few digit-bearing names: 44 62-character groups plus
/// `weY= aa` stay charged while the same line with only `weY=` was already
/// refused (2026-12-11 r14).
const SEPARATED_PAYLOAD_MIN: usize = 64;
/// Shortest bare whitespace-separated base64 group the unquoted reader
/// counts: 32 characters, the same floor as [`HEX_TEXT_RUN_FLOOR`] and
/// [`SHORT_B64URL_FLOOR`]. Bare text has no quote to bound a group, so below
/// it a digit-bearing identifier is indistinguishable from payload.
const BARE_B64_GROUP_MIN: usize = 32;

const ALLOWED_EXTENSIONS: &[&str] = &[
    "rs", "toml", "md", "txt", "lock", "yml", "yaml", "json", "hlsl", "hlsli", "ps1", "cmd", "sh", "py", "cpp",
];
const ALLOWED_NAMES: &[&str] = &[
    ".gitignore",
    ".gitattributes",
    ".editorconfig",
    ".lvinux-root",
    "pre-commit",
    "LICENSE",
    "LICENSE-MIT",
    "LICENSE-APACHE",
];

/// The checks a file can fail, so an exception can waive exactly one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Check {
    Extension,
    Size,
    Magic,
    Nul,
    EncodedRun,
    HexRun,
    NumericRun,
    EscapedBytes,
    Base64Bytes,
    HexBytes,
}

/// A path exempted from named checks, with a reason. Every check not named
/// here still runs on it. Keep this empty if at all possible.
struct Exception {
    path: &'static str,
    waived: &'static [Check],
    reason: &'static str,
}

/// Why the BCPack goldens waive the whole-file hex budget: their packed
/// strings are synthetic test vectors, generated by tools/gen_bcpack_goldens.py.
const GOLDENS: &str = "generated synthetic BCPack goldens (tools/gen_bcpack_goldens.py): the packed block bytes are the test vectors, not title data (confirmed by content 2026-12-09; docs/asset-policy.md). Only the whole-file hex budget is waived";

const EXCEPTIONS: &[Exception] = &[
    Exception {
        path: "crates/lvinux-formats/src/bcpack-tables.bin",
        // 78 KB of binary tables: no forbidden signature, under the size
        // limit, so only what being binary trips is waived.
        waived: &[Check::Extension, Check::Nul],
        reason: "the BCPack format's constant tables: nothing decodes without them and they cannot be derived (owner's decision, 2026-11-23; docs/asset-policy.md). Binary, so its extension and NUL checks alone are waived",
    },
    Exception {
        path: "crates/lvinux-loader/src/heap_sites/frame_users.rs",
        // Confirmed by content, 2026-12-09: 48 KB of generated Rust (recipe
        // rows, window offsets and BLAKE3-64 digests), no NUL bytes, no
        // forbidden signature; only the mechanical hex-run count trips, and
        // its whole-file totals are zero. The hex budget keeps running.
        waived: &[Check::HexRun],
        reason: "generated by the heap-hooks site generator the owner merged (28403581): rows of instruction recipes, window offsets and BLAKE3-64 digests, no title bytes (confirmed by content 2026-12-09; docs/asset-policy.md). Only the hex-run check is waived",
    },
    Exception {
        path: "crates/lvinux-formats/src/bcpack_goldens/bc1.rs",
        waived: &[Check::HexBytes],
        reason: GOLDENS,
    },
    Exception {
        path: "crates/lvinux-formats/src/bcpack_goldens/bc2.rs",
        waived: &[Check::HexBytes],
        reason: GOLDENS,
    },
    Exception {
        path: "crates/lvinux-formats/src/bcpack_goldens/bc3.rs",
        waived: &[Check::HexBytes],
        reason: GOLDENS,
    },
    Exception {
        path: "crates/lvinux-formats/src/bcpack_goldens/bc4.rs",
        waived: &[Check::HexBytes],
        reason: GOLDENS,
    },
    Exception {
        path: "crates/lvinux-formats/src/bcpack_goldens/bc5.rs",
        waived: &[Check::HexBytes],
        reason: GOLDENS,
    },
    Exception {
        path: "crates/lvinux-formats/src/bcpack_goldens/bc6.rs",
        waived: &[Check::HexBytes],
        reason: GOLDENS,
    },
    Exception {
        path: "crates/lvinux-formats/src/bcpack_goldens/bc7.rs",
        waived: &[Check::HexBytes],
        reason: GOLDENS,
    },
];

/// Signatures of formats that must never be committed.
const FORBIDDEN_MAGIC: &[(&[u8], &str)] = &[
    (b"MZ", "PE executable"),
    (b"DXBC", "shader container"),
    (b"DDS ", "DDS texture"),
    (b"RIFF", "RIFF (audio/video)"),
    (b"BC\xC0\xDE", "LLVM bitcode"),
    (b"Microsoft C/C++ MSF", "PDB"),
    (b"!<arch>", "library archive"),
    (b"PK\x03\x04", "zip"),
    (b"7z\xBC\xAF", "7-zip"),
    (b"MSCF", "cabinet"),
    (b"\xD0\xCF\x11\xE0", "MSI/OLE"),
];

pub fn run(root: &Path, staged: bool) -> Result<()> {
    let files = list_files(root, staged)?;
    let mut violations = Vec::new();
    for path in &files {
        let exception = EXCEPTIONS.iter().find(|e| e.path == path.as_str());
        let waived: &[Check] = exception.map(|e| e.waived).unwrap_or(&[]);
        let content = if staged {
            let out = Command::new("git")
                .args(["show", &format!(":{path}")])
                .current_dir(root)
                .output()?;
            if !out.status.success() {
                continue; // deleted in the index
            }
            out.stdout
        } else {
            match std::fs::read(root.join(path)) {
                Ok(c) => c,
                Err(_) => continue,
            }
        };
        for (_, problem) in check_with(path, &content, waived) {
            // A file that fails a check its exception does not waive names the
            // reason it was excepted at all, so the reader can weigh it.
            match exception {
                Some(e) => violations.push(format!("{path}: {problem} (exception: {})", e.reason)),
                None => violations.push(format!("{path}: {problem}")),
            }
        }
    }
    if violations.is_empty() {
        println!("asset policy: {} files ok", files.len());
        return Ok(());
    }
    for v in &violations {
        eprintln!("POLICY: {v}");
    }
    bail!(
        "{} asset-policy violation(s). Nothing from the game may be committed; \
         see docs/asset-policy.md",
        violations.len()
    )
}

fn list_files(root: &Path, staged: bool) -> Result<Vec<String>> {
    let git = |args: &[&str]| -> Result<Option<Vec<String>>> {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .context("running git")?;
        if !out.status.success() {
            return Ok(None);
        }
        Ok(Some(
            out.stdout
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).replace('\\', "/"))
                .collect(),
        ))
    };
    if staged {
        return git(&[
            "diff",
            "--cached",
            "--name-only",
            "--diff-filter=ACMR",
            "-z",
        ])?
        .context("--staged needs a git repository");
    }
    if let Some(mut tracked) = git(&[
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
    ])? {
        tracked.sort();
        tracked.dedup();
        return Ok(tracked);
    }
    // Not a git repository: walk everything except build output.
    Ok(walkdir::WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| !matches!(e.file_name().to_str(), Some("target" | ".git")))
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| {
            e.path()
                .strip_prefix(root)
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
        })
        .collect())
}

/// All problems with one file. Pure, for testing.
#[cfg(test)]
pub fn check(path: &str, content: &[u8]) -> Vec<String> {
    check_with(path, content, &[])
        .into_iter()
        .map(|(_, problem)| problem)
        .collect()
}

/// All problems with one file, minus the checks a named exception waives.
fn check_with(path: &str, content: &[u8], waived: &[Check]) -> Vec<(Check, String)> {
    let mut problems = Vec::new();
    let mut report = |check: Check, message: String| {
        if !waived.contains(&check) {
            problems.push((check, message));
        }
    };
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    // The launcher ships the root bindings.ini as its default key bindings.
    let allowed = path == "bindings.ini"
        || ALLOWED_NAMES.contains(&name)
        || ext
            .as_deref()
            .is_some_and(|e| ALLOWED_EXTENSIONS.contains(&e));
    if !allowed {
        report(Check::Extension, "file type not on the allowlist".to_owned());
    }
    // docs/asset-policy.md says "smaller than 1 MiB": exactly 1 MiB is refused.
    if content.len() >= MAX_FILE_SIZE {
        report(
            Check::Size,
            format!(
                "{} bytes is not under the {MAX_FILE_SIZE}-byte limit",
                content.len()
            ),
        );
    }
    for (magic, what) in FORBIDDEN_MAGIC {
        if content.starts_with(magic) {
            report(Check::Magic, format!("looks like a {what}"));
        }
    }
    if content.contains(&0) {
        report(Check::Nul, "binary content (NUL bytes)".to_owned());
        // The embedded-data checks are for text; a binary exception still
        // has to pass the size and magic checks above.
        return problems;
    }
    let kind = kind_of(path);
    let encoded = longest_encoded_run(content).unwrap_or(0);
    let encoded_url = longest_base64url_run(content);
    if encoded > MAX_ENCODED_RUN || encoded_url > MAX_ENCODED_RUN {
        let run = encoded.max(encoded_url);
        report(
            Check::EncodedRun,
            format!("{run}-character hex/base64 run (embedded data?)"),
        );
    } else {
        let (digits, hex_total) = hex_literal_profile(kind, content);
        if digits > MAX_ENCODED_RUN {
            report(
                Check::HexRun,
                format!("{digits} hex digits in one run of \\x/0x literals (embedded data?)"),
            );
        } else if hex_total > MAX_HEX_LITERAL_BYTES {
            report(
                Check::HexRun,
                format!(
                    "{hex_total} bytes of 0x literals in all (embedded data split into runs?)"
                ),
            );
        }
        let (numeric, numeric_total) = numeric_profile(kind, content);
        if numeric > MAX_NUMERIC_RUN {
            report(
                Check::NumericRun,
                format!(
                    "{numeric} digits in one run of decimal/binary/octal literals (embedded data?)"
                ),
            );
        } else if numeric_total > MAX_NUMERIC_TOTAL {
            report(
                Check::NumericRun,
                format!(
                    "{numeric_total} digits of decimal/binary/octal literals in all \
                     (embedded data split into runs?)"
                ),
            );
        }
    }
    // Payload split into literals shorter than the per-run floor: the quote is
    // what says the run is a literal's whole content, not a name or a word.
    let (short_hex, short_base64) = quoted_short_byte_count_kind(kind, content);
    let escaped = escaped_byte_count(content);
    if escaped > MAX_ESCAPED_BYTES {
        report(
            Check::EscapedBytes,
            format!("{escaped} bytes of escaped text in all (embedded data?)"),
        );
    }
    let base64 = base64_byte_count(content) + base64url_byte_count(content) + short_base64;
    if base64 > MAX_BASE64_BYTES {
        report(
            Check::Base64Bytes,
            format!("{base64} bytes of base64-looking text in all (embedded data?)"),
        );
    }
    let hex = hex_byte_count(path, content) + short_hex;
    if hex > MAX_HEX_BYTES {
        report(
            Check::HexBytes,
            format!("{hex} bytes of hex text in all (embedded data?)"),
        );
    }
    problems
}

/// Whether a byte can appear in a standard base64 (or hex) payload run.
fn is_payload(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')
}

/// Whether a byte can appear in a base64url payload run *inside a literal*.
/// `-` and `_` are base64url's extra characters; `_` is also an identifier
/// character, so the whole-file counters use [`is_base64url`] instead.
fn is_b64_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_')
}

/// Whether a byte can appear in a whole-file base64url run. `-` is the
/// base64url character an identifier cannot contain, so it alone anchors the
/// whole-file counter: runs of letters, digits and underscores are identifier
/// or test-name text in this tree (1,411 bytes of them in
/// `lvinux-gpu/src/hwrt.rs`), not payload. The literal rules read `_` as well
/// ([`is_b64_char`]), where a quote bounds the run.
fn is_base64url(b: u8) -> bool {
    is_payload(b) || b == b'-'
}

/// Longest run of characters that could be hex or standard base64 payload.
fn longest_encoded_run(content: &[u8]) -> Option<usize> {
    content.split(|b| !is_payload(*b)).map(<[u8]>::len).max()
}

/// Longest base64url run containing a `-` and at least one alphanumeric.
fn longest_base64url_run(content: &[u8]) -> usize {
    content
        .split(|b| !is_base64url(*b))
        .filter(|run| run.contains(&b'-') && run.iter().any(u8::is_ascii_alphanumeric))
        .map(<[u8]>::len)
        .max()
        .unwrap_or(0)
}

/// Bytes that base64url-shaped runs of at least [`BASE64_RUN_MIN`] characters
/// decode to, summed over the file. `is_payload` splits such a run at every
/// `-`, and the pieces are usually shorter than the floor, so the payload
/// counted zero (2026-12-10). A run must contain a `-`; see [`is_base64url`].
fn base64url_byte_count(content: &[u8]) -> usize {
    content
        .split(|b| !is_base64url(*b))
        .filter(|run| {
            run.len() >= BASE64_RUN_MIN
                && run.contains(&b'-')
                && run.iter().any(u8::is_ascii_alphanumeric)
        })
        .map(|run| run.len() * 3 / 4)
        .sum()
}

/// Bytes that escaped text anywhere in the file decodes to: `\xHH`, `\u{...}`,
/// `\uNNNN`, `\UNNNNNNNN` and octal `\NNN`. Splitting the same bytes into many
/// short literals keeps every per-run check quiet; the total is what gives the
/// shape away. A doubled backslash is an escaped backslash and does not start
/// an escape, so `\\x41` correctly counts nothing.
fn escaped_byte_count(content: &[u8]) -> usize {
    let mut count = 0;
    let mut i = 0;
    while i < content.len() {
        if content[i] != b'\\' {
            i += 1;
            continue;
        }
        let Some(&next) = content.get(i + 1) else {
            break;
        };
        if next == b'\\' {
            i += 2;
            continue;
        }
        if matches!(next, b'x' | b'X')
            && content.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
            && content.get(i + 3).is_some_and(u8::is_ascii_hexdigit)
        {
            count += 1;
            i += 4;
            continue;
        }
        // Rust's `\u{...}`, one to six hex digits.
        if next == b'u' && content.get(i + 2) == Some(&b'{') {
            let mut j = i + 3;
            let mut value = 0u32;
            let mut digits = 0;
            while let Some(&b) = content.get(j) {
                let Some(d) = (b as char).to_digit(16) else { break };
                if digits == 6 {
                    break;
                }
                value = value * 16 + d;
                j += 1;
                digits += 1;
            }
            if digits > 0 && content.get(j) == Some(&b'}') {
                count += utf8_bytes(value);
                i = j + 1;
                continue;
            }
        }
        // `\uNNNN` (C, HLSL, JSON) and `\UNNNNNNNN` (C).
        if next == b'u'
            && i + 5 < content.len()
            && let Some(value) = hex_value(&content[i + 2..i + 6])
        {
            count += utf8_bytes(value);
            i += 6;
            continue;
        }
        if next == b'U'
            && i + 9 < content.len()
            && let Some(value) = hex_value(&content[i + 2..i + 10])
        {
            count += utf8_bytes(value);
            i += 10;
            continue;
        }
        // Octal, one to three digits.
        if (b'0'..=b'7').contains(&next) {
            let mut j = i + 1;
            let mut n = 0;
            while n < 3 && content.get(j).is_some_and(|b| (b'0'..=b'7').contains(b)) {
                j += 1;
                n += 1;
            }
            count += 1;
            i = j;
            continue;
        }
        i += 1;
    }
    count
}

/// Value of a run of exactly four or eight hex digits, if every byte is one.
fn hex_value(digits: &[u8]) -> Option<u32> {
    let mut value = 0u32;
    for &b in digits {
        value = value * 16 + (b as char).to_digit(16)?;
    }
    Some(value)
}

/// UTF-8 length of a code point, the bytes a `\u` escape decodes to.
fn utf8_bytes(value: u32) -> usize {
    match value {
        0..=0x7f => 1,
        0x80..=0x7ff => 2,
        0x800..=0xffff => 3,
        _ => 4,
    }
}

/// Bytes that base64-shaped runs of at least [`BASE64_RUN_MIN`] characters
/// decode to, summed over the file. Runs of only hex digits are hashes
/// (`Cargo.lock`'s checksums are 64 characters), not payload.
fn base64_byte_count(content: &[u8]) -> usize {
    content
        .split(|b| !is_payload(*b))
        .filter(|run| run.len() >= BASE64_RUN_MIN && !run.iter().all(u8::is_ascii_hexdigit))
        .map(|run| run.len() * 3 / 4)
        .sum()
}

/// The syntax family a file is read with. Quote pairing depends on it: a
/// quote inside a comment, a char literal, a raw string or prose is not a
/// literal delimiter, and pairing across those flipped every later span
/// (2026-12-10). Everything not listed is read line by line
/// ([`scan_line_local`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Rust,
    CLike,
    Toml,
    Json,
    Python,
    Shell,
    PowerShell,
    Markdown,
    LineLocal,
}

/// The kind of a path, from its extension. `pre-commit` is a shell script
/// without one; `.cmd`, YAML, INI, attribute and text files pair quotes per
/// line, as do Markdown prose and unknown names.
fn kind_of(path: &str) -> Kind {
    let name = path.rsplit('/').next().unwrap_or(path);
    if name == "pre-commit" {
        return Kind::Shell;
    }
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("rs") => Kind::Rust,
        Some("hlsl" | "hlsli" | "cpp") => Kind::CLike,
        Some("toml" | "lock") => Kind::Toml,
        Some("json") => Kind::Json,
        Some("py") => Kind::Python,
        Some("sh") => Kind::Shell,
        Some("ps1") => Kind::PowerShell,
        Some("md") => Kind::Markdown,
        _ => Kind::LineLocal,
    }
}

/// Literal interiors and comment ranges found in one file.
#[derive(Default)]
struct Scan {
    /// `(interior start, interior end)` of each string literal.
    literals: Vec<(usize, usize)>,
    /// Byte ranges occupied by comments, markers included. Used to ignore
    /// padding (with whitespace) when grouping letter-only chunks, and by the
    /// numeric and `0x` counters, whose digits inside a comment are prose.
    comments: Vec<(usize, usize)>,
    /// Byte ranges of Markdown prose, fences excluded. The numeric and `0x`
    /// counters skip them: a documentation list of 1,030 digits is prose, not
    /// a numeric initializer array (2026-12-10). Their quoted chunks are still
    /// read, line by line, by [`scan_line_local`].
    prose: Vec<(usize, usize)>,
}

/// Reads a file with the syntax of `kind`.
fn scan(kind: Kind, content: &[u8]) -> Scan {
    let mut out = Scan::default();
    match kind {
        Kind::Markdown => scan_markdown(content, 0, content.len(), &mut out),
        Kind::LineLocal => scan_line_local(content, 0, content.len(), &mut out),
        _ => scan_code(kind, content, 0, content.len(), &mut out),
    }
    // The syntax scan can pair a stray quote with a later literal and move the
    // payload chunks outside every span (2026-12-10). Reading every line on
    // its own recovers them: a pair the syntax reader did not already cover is
    // a literal here. A quote that closes *on its line* is therefore never
    // lost, whatever the syntax reader made of the quotes around it.
    supplement_line_local(content, &mut out.literals);
    out.literals.sort_unstable();
    out
}

/// Adds the line-local quote pairs that no literal from the syntax scan
/// contains. Pairs inside a literal are its content, not delimiters, and are
/// skipped, so a normal line adds nothing.
fn supplement_line_local(content: &[u8], literals: &mut Vec<(usize, usize)>) {
    literals.sort_unstable();
    let mut extra = Vec::new();
    let mut line_start = 0;
    while line_start < content.len() {
        let line_end = content[line_start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(content.len(), |p| line_start + p);
        let mut open = None;
        for (offset, &b) in content[line_start..line_end].iter().enumerate() {
            if b != b'"' {
                continue;
            }
            let at = line_start + offset;
            match open.take() {
                None => open = Some(at + 1),
                Some(start) => {
                    let span = (start, at);
                    let first = literals
                        .partition_point(|&(lit_start, _)| lit_start <= span.0)
                        .saturating_sub(1);
                    let covered = literals
                        .get(first)
                        .is_some_and(|&(lit_start, lit_end)| lit_start <= span.0 && span.1 <= lit_end);
                    if !covered {
                        extra.push(span);
                    }
                }
            }
        }
        if line_end == content.len() {
            break;
        }
        line_start = line_end + 1;
    }
    literals.extend(extra);
}

/// Pairs double quotes within each line of `content[from..to]`. A quote that
/// does not close on its line is an apostrophe or a quotation mark in prose,
/// not a literal, and affects nothing: it cannot shift a later span. Used for
/// prose-like files and for the text inside comments, where a payload split
/// into quoted chunks is still read but a stray quote is harmless.
fn scan_line_local(content: &[u8], from: usize, to: usize, out: &mut Scan) {
    let mut line_start = from;
    while line_start < to {
        let line_end = content[line_start..to]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(to, |p| line_start + p);
        let mut open = None;
        for (offset, &b) in content[line_start..line_end].iter().enumerate() {
            if b != b'"' {
                continue;
            }
            let at = line_start + offset;
            match open.take() {
                None => open = Some(at + 1),
                Some(start) => out.literals.push((start, at)),
            }
        }
        if line_end == to {
            break;
        }
        line_start = line_end + 1;
    }
}

/// Reads fenced code blocks as code, everything else as prose. Prose is still
/// read for quoted chunks, line by line ([`scan_line_local`]), because a
/// 4,096-byte payload written as 63-character quoted literals in Markdown
/// prose counted zero on 2026-12-10; a fenced block keeps its language's
/// syntax, so a prose quote cannot shift a literal inside it.
fn scan_markdown(content: &[u8], from: usize, to: usize, out: &mut Scan) {
    let mut line_start = from;
    let mut fence: Option<(u8, usize, Kind)> = None;
    let mut prose_start = from;
    while line_start < to {
        let line_end = content[line_start..to]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(to, |p| line_start + p);
        let trimmed = content[line_start..line_end].trim_ascii();
        if let Some((marker, run)) = fence_marker(trimmed) {
            match fence {
                None => {
                    scan_prose(content, prose_start, line_start, out);
                    let kind = fence_kind(trimmed[run..].trim_ascii());
                    fence = Some((marker, run, kind));
                    prose_start = line_end.saturating_add(1).min(to);
                }
                Some((open, open_run, kind)) => {
                    if marker == open && run >= open_run {
                        scan_fenced(kind, content, prose_start, line_start, out);
                        fence = None;
                        prose_start = line_end.saturating_add(1).min(to);
                    }
                }
            }
        }
        if line_end == to {
            break;
        }
        line_start = line_end + 1;
    }
    match fence {
        Some((_, _, kind)) => scan_fenced(kind, content, prose_start, to, out),
        None => scan_prose(content, prose_start, to, out),
    }
}

/// Reads a prose range: line-local literals, and the range itself recorded for
/// the counters that must not read prose as code.
fn scan_prose(content: &[u8], from: usize, to: usize, out: &mut Scan) {
    if from < to {
        out.prose.push((from, to));
        scan_line_local(content, from, to, out);
    }
}

/// A fence marker on a line: the marker byte and its run length, for three or
/// more backticks or tildes.
fn fence_marker(line: &[u8]) -> Option<(u8, usize)> {
    let &first = line.first()?;
    if !matches!(first, b'`' | b'~') {
        return None;
    }
    let run = line.iter().take_while(|&&b| b == first).count();
    (run >= 3).then_some((first, run))
}

/// The language an opening fence's info string names.
fn fence_kind(info: &[u8]) -> Kind {
    let word = info
        .split(|b| b.is_ascii_whitespace())
        .next()
        .unwrap_or_default();
    let word = String::from_utf8_lossy(word).to_ascii_lowercase();
    match word.as_str() {
        "rust" | "rs" => Kind::Rust,
        "c" | "cpp" | "c++" | "hlsl" | "hlsli" => Kind::CLike,
        "toml" => Kind::Toml,
        "json" => Kind::Json,
        "python" | "py" => Kind::Python,
        "sh" | "bash" | "shell" | "zsh" => Kind::Shell,
        "powershell" | "ps1" | "pwsh" => Kind::PowerShell,
        _ => Kind::LineLocal,
    }
}

/// Reads a fenced block with its language's syntax, or line by line when the
/// language is unknown.
fn scan_fenced(kind: Kind, content: &[u8], from: usize, to: usize, out: &mut Scan) {
    if kind == Kind::LineLocal {
        scan_line_local(content, from, to, out);
    } else {
        scan_code(kind, content, from, to, out);
    }
}

/// Reads code with a state machine per language: comments are skipped, char
/// literals are not strings, and string literals honour the language's
/// escapes and raw forms. Quoted text inside comments is read line by line
/// ([`scan_line_local`]), so a split payload in a comment is still counted
/// while a lone quote in one shifts nothing.
fn scan_code(kind: Kind, content: &[u8], from: usize, to: usize, out: &mut Scan) {
    let mut i = from;
    while i < to {
        let b = content[i];
        match kind {
            Kind::Rust | Kind::CLike => {
                if b == b'/' && content.get(i + 1) == Some(&b'/') {
                    i = comment(content, i, to, 2, out);
                } else if b == b'/' && content.get(i + 1) == Some(&b'*') {
                    let close = block_comment(content, i, to, kind == Kind::Rust);
                    let end = close.unwrap_or(to);
                    out.comments.push((i, end));
                    scan_line_local(content, i + 2, end.saturating_sub(2).max(i + 2), out);
                    i = end;
                } else if kind == Kind::Rust && b == b'r' {
                    match raw_string(content, i, to) {
                        Some((end, span)) => {
                            out.literals.push(span);
                            i = end;
                        }
                        None => i += 1,
                    }
                } else if kind == Kind::CLike && b == b'R' {
                    match cpp_raw_string(content, i, to) {
                        Some((end, span)) => {
                            out.literals.push(span);
                            i = end;
                        }
                        None => i += 1,
                    }
                } else if b == b'"' {
                    match escaped_string(content, i, to, b'"', b'\\') {
                        Some((end, span)) => {
                            out.literals.push(span);
                            i = end;
                        }
                        None => i += 1,
                    }
                } else if b == b'\'' {
                    let end = if kind == Kind::Rust {
                        rust_char(content, i, to)
                    } else {
                        clike_char(content, i, to)
                    };
                    i = end.unwrap_or(i + 1);
                } else {
                    i += 1;
                }
            }
            Kind::Toml => {
                if b == b'#' {
                    i = comment(content, i, to, 1, out);
                } else if b == b'"' {
                    if content[i..to].starts_with(b"\"\"\"") {
                        match triple_string(content, i, to, b'"', Some(b'\\')) {
                            Some((end, span)) => {
                                out.literals.push(span);
                                i = end;
                            }
                            None => i += 1,
                        }
                    } else {
                        match escaped_string(content, i, to, b'"', b'\\') {
                            Some((end, span)) => {
                                out.literals.push(span);
                                i = end;
                            }
                            None => i += 1,
                        }
                    }
                } else if b == b'\'' {
                    if content[i..to].starts_with(b"'''") {
                        match triple_string(content, i, to, b'\'', None) {
                            Some((end, span)) => {
                                out.literals.push(span);
                                i = end;
                            }
                            None => i += 1,
                        }
                    } else {
                        match plain_string(content, i, to, b'\'') {
                            Some((end, span)) => {
                                out.literals.push(span);
                                i = end;
                            }
                            None => i += 1,
                        }
                    }
                } else {
                    i += 1;
                }
            }
            Kind::Json => {
                if b == b'"' {
                    match escaped_string(content, i, to, b'"', b'\\') {
                        Some((end, span)) => {
                            out.literals.push(span);
                            i = end;
                        }
                        None => i += 1,
                    }
                } else {
                    i += 1;
                }
            }
            Kind::Python => {
                if b == b'#' {
                    i = comment(content, i, to, 1, out);
                } else if matches!(b, b'"' | b'\'') {
                    if content[i..to].starts_with(&[b, b, b]) {
                        match triple_string(content, i, to, b, Some(b'\\')) {
                            Some((end, span)) => {
                                out.literals.push(span);
                                i = end;
                            }
                            None => i += 1,
                        }
                    } else {
                        match escaped_string(content, i, to, b, b'\\') {
                            Some((end, span)) => {
                                out.literals.push(span);
                                i = end;
                            }
                            None => i += 1,
                        }
                    }
                } else {
                    i += 1;
                }
            }
            Kind::Shell => {
                if b == b'#' && shell_comment_start(content, i, from) {
                    i = comment(content, i, to, 1, out);
                } else if b == b'\'' {
                    match plain_string(content, i, to, b'\'') {
                        Some((end, span)) => {
                            out.literals.push(span);
                            i = end;
                        }
                        None => i += 1,
                    }
                } else if b == b'"' {
                    match escaped_string(content, i, to, b'"', b'\\') {
                        Some((end, span)) => {
                            out.literals.push(span);
                            i = end;
                        }
                        None => i += 1,
                    }
                } else {
                    i += 1;
                }
            }
            Kind::PowerShell => {
                if b == b'@' && matches!(content.get(i + 1), Some(b'"' | b'\'')) {
                    match ps_here_string(content, i, to) {
                        Some((end, span)) => {
                            out.literals.push(span);
                            i = end;
                        }
                        None => i += 1,
                    }
                } else if b == b'<' && content.get(i + 1) == Some(&b'#') {
                    let close = find_bytes(content, i + 2, to, b"#>");
                    let end = close.map_or(to, |at| at + 2);
                    out.comments.push((i, end));
                    scan_line_local(content, i + 2, end.saturating_sub(2).max(i + 2), out);
                    i = end;
                } else if b == b'#' {
                    i = comment(content, i, to, 1, out);
                } else if b == b'\'' {
                    match ps_single(content, i, to) {
                        Some((end, span)) => {
                            out.literals.push(span);
                            i = end;
                        }
                        None => i += 1,
                    }
                } else if b == b'"' {
                    match ps_double(content, i, to) {
                        Some((end, span)) => {
                            out.literals.push(span);
                            i = end;
                        }
                        None => i += 1,
                    }
                } else {
                    i += 1;
                }
            }
            Kind::Markdown | Kind::LineLocal => i += 1,
        }
    }
}

/// Skips a line comment whose marker is `marker` bytes at `start`; returns the
/// index of the newline (or `to`). The comment's text is read line by line for
/// quoted chunks.
fn comment(content: &[u8], start: usize, to: usize, marker: usize, out: &mut Scan) -> usize {
    let end = content[start..to]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(to, |p| start + p);
    out.comments.push((start, end));
    scan_line_local(content, (start + marker).min(end), end, out);
    end
}

/// Index just past the end of a block comment at `start`, or `None` if it
/// never closes. Rust's block comments nest; C's and HLSL's do not.
fn block_comment(content: &[u8], start: usize, to: usize, nested: bool) -> Option<usize> {
    let mut depth = 1usize;
    let mut i = start + 2;
    while i + 1 < to {
        if nested && content[i] == b'/' && content[i + 1] == b'*' {
            depth += 1;
            i += 2;
        } else if content[i] == b'*' && content[i + 1] == b'/' {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return Some(i);
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Whether the `#` at `at` starts a shell comment: at the start of the file, a
/// line, or after whitespace or a command separator.
fn shell_comment_start(content: &[u8], at: usize, from: usize) -> bool {
    at == from
        || content
            .get(at.wrapping_sub(1))
            .is_some_and(|b| b.is_ascii_whitespace() || matches!(b, b';' | b'|' | b'&' | b'(' | b')'))
}

/// A backslash-escaped string starting at `open`; returns the index past the
/// closing quote and the interior span. `escape` is `\\` for most languages
/// and a backtick for PowerShell.
fn escaped_string(
    content: &[u8],
    open: usize,
    to: usize,
    quote: u8,
    escape: u8,
) -> Option<(usize, (usize, usize))> {
    let mut i = open + 1;
    while i < to {
        if content[i] == escape {
            i += 2;
            continue;
        }
        if content[i] == quote {
            return Some((i + 1, (open + 1, i)));
        }
        i += 1;
    }
    None
}

/// A string with no escapes, closing at the next `quote` (TOML literal and
/// shell single-quoted strings).
fn plain_string(
    content: &[u8],
    open: usize,
    to: usize,
    quote: u8,
) -> Option<(usize, (usize, usize))> {
    let close = content[open + 1..to].iter().position(|&b| b == quote)? + open + 1;
    Some((close + 1, (open + 1, close)))
}

/// A triple-quoted string (Python, TOML). `escape` is `Some` when backslash
/// escapes apply; the closing delimiter is three quotes.
fn triple_string(
    content: &[u8],
    open: usize,
    to: usize,
    quote: u8,
    escape: Option<u8>,
) -> Option<(usize, (usize, usize))> {
    let mut i = open + 3;
    while i + 2 < to {
        if escape.is_some_and(|e| content[i] == e) {
            i += 2;
            continue;
        }
        if content[i] == quote && content[i + 1] == quote && content[i + 2] == quote {
            return Some((i + 3, (open + 3, i)));
        }
        i += 1;
    }
    None
}

/// A Rust raw string (`r"..."`, `r#"..."#`, `br##"..."##`): the closing quote
/// is the first `"` followed by the opening count of `#`. Backslash is
/// content, not an escape.
fn raw_string(content: &[u8], at: usize, to: usize) -> Option<(usize, (usize, usize))> {
    let mut hashes = 0;
    let mut j = at + 1;
    while content.get(j) == Some(&b'#') {
        hashes += 1;
        j += 1;
    }
    if content.get(j) != Some(&b'"') {
        return None;
    }
    let start = j + 1;
    let mut k = start;
    while k < to {
        if content[k] == b'"'
            && k + 1 + hashes <= to
            && content[k + 1..k + 1 + hashes]
                .iter()
                .all(|&b| b == b'#')
        {
            return Some((k + 1 + hashes, (start, k)));
        }
        k += 1;
    }
    None
}

/// A C++ raw string (`R"delim( ... )delim"`, also behind `u8`, `u`, `U` or
/// `L`): the delimiter is at most 16 characters, none of space, `(`, `)` or
/// backslash, and the literal ends at `)delim"`. Backslash is content and a
/// quote inside does not close it, so `R"(a " b)"` is one literal (2026-12-10:
/// a quote in a raw string used to shift every later span in an allowed
/// language).
fn cpp_raw_string(content: &[u8], at: usize, to: usize) -> Option<(usize, (usize, usize))> {
    if content.get(at) != Some(&b'R') || content.get(at + 1) != Some(&b'"') {
        return None;
    }
    let mut j = at + 2;
    while j < to
        && j - (at + 2) < 16
        && !matches!(content[j], b'(' | b')' | b'\\' | b' ' | b'\t' | b'\n' | b'\r')
    {
        j += 1;
    }
    let delim = content.get(at + 2..j)?;
    if content.get(j) != Some(&b'(') || delim.len() > 16 {
        return None;
    }
    let start = j + 1;
    let mut k = start;
    while k + 1 + delim.len() < to {
        if content[k] == b')'
            && content.get(k + 1..k + 1 + delim.len()) == Some(delim)
            && content.get(k + 1 + delim.len()) == Some(&b'"')
        {
            return Some((k + 2 + delim.len(), (start, k)));
        }
        k += 1;
    }
    None
}

/// A PowerShell here-string (`@" ... "@` or `@' ... '@`): the closing quote
/// must be followed by `@`. Everything between is content, quotes included, so
/// the stray quotes in a here-string cannot shift a later literal.
fn ps_here_string(content: &[u8], at: usize, to: usize) -> Option<(usize, (usize, usize))> {
    let quote = *content.get(at + 1)?;
    if content.get(at) != Some(&b'@') || !matches!(quote, b'"' | b'\'') {
        return None;
    }
    let start = at + 2;
    let mut k = start;
    while k + 1 < to {
        if content[k] == quote && content[k + 1] == b'@' {
            return Some((k + 2, (start, k)));
        }
        k += 1;
    }
    None
}

/// A Rust char literal at `'`: one character or one escape, then `'`. A
/// lifetime or an apostrophe fails this shape and is skipped.
fn rust_char(content: &[u8], at: usize, to: usize) -> Option<usize> {
    let at_byte = |k: usize| if k < to { content.get(k).copied() } else { None };
    let mut j = at + 1;
    let b = at_byte(j)?;
    if b == b'\'' {
        return None;
    }
    if b == b'\\' {
        j += 1;
        match at_byte(j)? {
            b'x' => {
                if !at_byte(j + 1).is_some_and(|b| b.is_ascii_hexdigit())
                    || !at_byte(j + 2).is_some_and(|b| b.is_ascii_hexdigit())
                {
                    return None;
                }
                j += 3;
            }
            b'u' if at_byte(j + 1) == Some(b'{') => {
                j += 2;
                let mut digits = 0;
                while at_byte(j).is_some_and(|b| b.is_ascii_hexdigit()) && digits < 6 {
                    j += 1;
                    digits += 1;
                }
                if digits == 0 || at_byte(j) != Some(b'}') {
                    return None;
                }
                j += 1;
            }
            b'n' | b'r' | b't' | b'0' | b'\\' | b'\'' | b'"' => j += 1,
            _ => return None,
        }
    } else {
        j += utf8_len(b);
    }
    (at_byte(j) == Some(b'\'')).then_some(j + 1)
}

/// A C-like char literal: any escape or character up to the next `'` on the
/// same line. A lifetime does not exist in these languages.
fn clike_char(content: &[u8], at: usize, to: usize) -> Option<usize> {
    let limit = (at + 16).min(to);
    let mut j = at + 1;
    while j < limit {
        match content[j] {
            b'\'' => return Some(j + 1),
            b'\n' | b'\r' => return None,
            _ => j += 1,
        }
    }
    None
}

/// Length in bytes of the UTF-8 character starting with `b`, or 1.
fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else if b >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

/// A PowerShell single-quoted string: `''` is an escaped quote inside.
fn ps_single(content: &[u8], open: usize, to: usize) -> Option<(usize, (usize, usize))> {
    let mut i = open + 1;
    while i < to {
        if content[i] == b'\'' {
            if content.get(i + 1) == Some(&b'\'') {
                i += 2;
                continue;
            }
            return Some((i + 1, (open + 1, i)));
        }
        i += 1;
    }
    None
}

/// A PowerShell double-quoted string: a backtick escapes the next byte and
/// `""` is an escaped quote.
fn ps_double(content: &[u8], open: usize, to: usize) -> Option<(usize, (usize, usize))> {
    let mut i = open + 1;
    while i < to {
        if content[i] == b'`' {
            i += 2;
            continue;
        }
        if content[i] == b'"' {
            if content.get(i + 1) == Some(&b'"') {
                i += 2;
                continue;
            }
            return Some((i + 1, (open + 1, i)));
        }
        i += 1;
    }
    None
}

/// First occurrence of `needle` at or after `from`, before `to`.
fn find_bytes(content: &[u8], from: usize, to: usize, needle: &[u8]) -> Option<usize> {
    content[from..to]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|p| from + p)
}

/// The lines of one literal interior: split at real newlines and at the
/// escaped newlines `\n`/`\r`, so a payload written as one physical line of
/// escapes is read the same way. `\\` consumes both bytes and starts no
/// escape. Returns `(line start, line end)` in file coordinates.
fn literal_lines(content: &[u8], start: usize, end: usize) -> Vec<(usize, usize)> {
    let span = &content[start..end];
    let mut lines = Vec::new();
    let mut line_start = 0;
    let mut i = 0;
    while i < span.len() {
        let (skip, breaks) = match span[i] {
            b'\n' | b'\r' => (1, true),
            b'\\' => match span.get(i + 1) {
                Some(b'n' | b'r') => (2, true),
                Some(_) => (2, false),
                None => (1, false),
            },
            _ => (1, false),
        };
        if breaks {
            lines.push((start + line_start, start + i));
            line_start = i + skip;
        }
        i += skip;
    }
    lines.push((start + line_start, start + span.len()));
    lines
}

/// Bytes in one line of a quoted dump: two or more hex groups separated by
/// whitespace or commas, or an `xxd` line with its address column. The groups
/// must contain both a digit and a letter `a`-`f`: a literal of only digits is
/// a decimal list, and one of only letters `a`-`f` is hex-word prose; neither
/// can encode an arbitrary byte (10 and 6 of 16 nibble values). Group length
/// is not capped (a 34-digit group still counts) and need not be even. A line
/// prefix copied from a log or a Markdown block (a marker, a timestamp, a
/// `Note:` label, a `data` word) is not a group: an address column may follow
/// it, and without one the hex run at the end of the line is the dump. In that
/// second shape a prefix token is a label when it carries punctuation, when it
/// is an all-letter word shorter than [`PAYLOAD_LETTER_MIN`], or when it is
/// alphanumeric and the hex run is a real `xxd` row of eight bytes or more
/// (`data1`, `contentsdump`); a payload chunk ahead of `a1 b1` is none of
/// those, because its run is two bytes. The letter chunks before the run are
/// charged by the literal path's own scan (every all-letter token longer than
/// [`PAYLOAD_LETTER_MIN`] on a line that carries a hex token), so this reader
/// decides only how the run is charged, never whether the chunk is
/// (2026-12-11 r17 rounds 4 and 5). In
/// bare text (`bare`) any preceding token is a label: bare hex groups have no
/// other reader, so those two labels must not free the dump either
/// (rounds 2, 3).
fn dump_line_bytes(line: &[u8], bare: bool) -> Option<usize> {
    // A dump copied out of a log or a Markdown block often keeps a line
    // prefix: `# 00000000: 4d 5a ...`. The prefix is not a hex group, and
    // treating it as one freed the whole dump (2026-12-11). Strip marker
    // characters and the whitespace after them before reading the columns.
    let mut line = line;
    loop {
        let trimmed = line.trim_ascii_start();
        line = match trimmed {
            [b'#' | b'/' | b';', tail @ ..] => tail,
            _ => break,
        };
    }
    let mut tokens: Vec<(usize, &[u8])> = Vec::new();
    let mut cursor = 0;
    while cursor < line.len() {
        let separator = |b: u8| b.is_ascii_whitespace() || b == b',';
        while cursor < line.len() && separator(line[cursor]) {
            cursor += 1;
        }
        let start = cursor;
        while cursor < line.len() && !separator(line[cursor]) {
            cursor += 1;
        }
        if cursor > start {
            tokens.push((start, &line[start..cursor]));
        }
    }
    if tokens.len() < 2 {
        return None;
    }
    // A group of [`HEX_TEXT_RUN_FLOOR`] characters or more is one payload run
    // to [`hex_byte_count`], which counts its bytes; charging it here as well
    // doubled a file of 64-character groups (2026-12-11).
    let charge = |bytes: &mut usize, token: &[u8]| {
        if token.len() < HEX_TEXT_RUN_FLOOR {
            *bytes += token.len() / 2;
        }
    };
    let group = |token: &[u8]| token.len() >= 2 && token.iter().all(u8::is_ascii_hexdigit);
    // An address column may itself follow a log prefix: a copied line reads
    // `2026-12-11 12:00:00.123 00000000: 4d 5a ...`, and the timestamp is not
    // a hex group. Find the `NNNNNNNN:` column anywhere, then read the groups
    // after it; an ASCII gutter after the columns stops the count. Looking
    // only at the first token freed 128 such lines (2,048 bytes) on
    // 2026-12-11.
    let address = tokens.iter().position(|(_, token)| {
        token.strip_suffix(b":").is_some_and(|address| {
            address.len() >= 2 && address.iter().all(u8::is_ascii_hexdigit)
        })
    });
    if let Some(at) = address {
        let mut bytes = 0;
        let mut groups = 0;
        let mut letter = false;
        let mut digit = false;
        for (_, token) in &tokens[at + 1..] {
            if !group(token) {
                break;
            }
            charge(&mut bytes, token);
            groups += 1;
            letter |= token.iter().any(|b| matches!(b, b'a'..=b'f' | b'A'..=b'F'));
            digit |= token.iter().any(u8::is_ascii_digit);
        }
        if groups >= 1 && letter && digit {
            return Some(bytes);
        }
    }
    // Without an address column the dump is the run of hex groups at the end
    // of the line; everything before that run (`2026-12-11 12:00:00.123`,
    // `Note:`, `data`) is a copied prefix, not a column. A prefix token is a
    // label when it carries punctuation (a timestamp, a label) or when it is
    // a short all-letter word: `data` is itself all base64 characters, so the
    // punctuation-only rule rejected the line and freed every word-prefixed
    // dump (2026-12-11 r16). The eight-letter cap then freed a 9-letter label
    // (`timestamp 4d 5a ...`), and dropping the cap entirely let a 63-letter
    // payload chunk become a "prefix", taking its line away from the
    // separated-groups reader (2026-12-11 r17). The boundary is the letter
    // chunk's own payload floor ([`PAYLOAD_LETTER_MIN`]): a shorter all-letter
    // token is a name or a label; a longer one is payload and must be read as
    // such. Inside a literal a token with a digit (`data1`) or of the floor
    // length (`contentsdump`) is a payload chunk, not a prefix, while the run
    // is only `a1 b1`; but the literal path saw 128 dumps behind either token
    // charged by neither reader, because the dump's 2-character groups also
    // reset the separated reader's sub-32 run (2026-12-11 r17 round 3). So an
    // alphanumeric token is also a label when the run is a real xxd row of
    // eight bytes or more: less than that stays payload, keeping a 63-letter
    // chunk ahead of `a1 b1` for the separated-groups reader. The chunk itself
    // is charged whether or not this reader accepts the run: the literal path
    // charges every all-letter token longer than the floor on a line that
    // carries a hex token, so the dump classification decides only how the run
    // is charged (2026-12-11 r17 rounds 4 and 5). In bare text any token
    // before the run is a label,
    // because bare hex groups have no other reader (2026-12-11 r17 round 2).
    let mut start = tokens.len();
    while start > 0 && group(tokens[start - 1].1) {
        start -= 1;
    }
    if tokens.len() - start < 2 {
        return None;
    }
    let mut bytes = 0;
    let mut letter = false;
    let mut digit = false;
    for (_, token) in &tokens[start..] {
        charge(&mut bytes, token);
        letter |= token.iter().any(|b| matches!(b, b'a'..=b'f' | b'A'..=b'F'));
        digit |= token.iter().any(u8::is_ascii_digit);
    }
    if !(letter && digit) {
        return None;
    }
    let dump_scale =
        bytes >= 8 || tokens[start..].iter().any(|(_, t)| t.len() >= HEX_TEXT_RUN_FLOOR);
    let prefix = |token: &[u8]| {
        bare
            || token.iter().any(|b| !is_b64_char(*b))
            || (token.len() < PAYLOAD_LETTER_MIN && token.iter().all(u8::is_ascii_alphabetic))
            || (dump_scale && token.iter().all(u8::is_ascii_alphanumeric))
    };
    if start > 0 && !tokens[..start].iter().any(|(_, token)| prefix(token)) {
        return None;
    }
    Some(bytes)
}

/// Bytes that short quoted payload text decodes to, as (hex, base64).
///
/// [`base64_byte_count`], [`base64url_byte_count`] and [`hex_byte_count`] only
/// see runs of [`BASE64_RUN_MIN`] characters or more (32 for
/// [`hex_byte_count`], since 2026-12-11), so a payload split into shorter
/// pieces counted zero bytes: 30,000 bytes as 635 63-character literals
/// passed every check (2026-12-09). Literals are located by the file's syntax
/// ([`scan`]), so a quote in a comment, a char literal, a raw string or prose
/// no longer shifts a later span (2026-12-10). Each line of a literal is then
/// read the way a one-line literal is:
///
/// * a dump ([`dump_line_bytes`]): two or more hex groups separated by spaces
///   or commas (xxd's `-g1` through `-g16`, any group length), or a real xxd
///   line with an address column (its ASCII gutter, if present, only stops
///   the count). A log line's marker or timestamp prefix (`# 00000000: ...`,
///   `2026-12-11 12:00:00.123 00000000: ...`) is stripped first, and the
///   address column may follow it, because treating the prefix as a hex
///   group freed whole dumps (2026-12-11). The groups must hold both a digit
///   and a letter `a`-`f`; a decimal list (`"42, 42, ..."`) and hex-word
///   prose (`"dead beef"`) hold one or the other and charge nothing. A group
///   of [`HEX_TEXT_RUN_FLOOR`] characters or more is one whole-file run and is
///   counted there, so a 64-character group is not charged twice;
/// * a line of two or more payload groups separated by whitespace, commas or
///   semicolons, every group of two or more characters and, but for one short
///   remainder, every group holding both a digit and a letter
///   ([`separated_payload_groups`]). This is a payload split *inside* one
///   literal (`"<62 chars>, <62 chars>, ..."`), which a whole-line run check
///   never saw; the remainder (`weY=`) is what a chunked payload ends with, and
///   requiring every group to pass made the whole line free on 2026-12-10.
///   Groups are maximal runs of payload characters ([`is_b64_char`], so
///   base64url's `-` and `_` count): a one-character token or a token of
///   punctuation only (`!`, `!!`) is punctuation and is ignored, and
///   punctuation attached to a group (`weY=!`) is not part of it — appending
///   any of them freed the line on 2026-12-11. A failing group longer than
///   [`SEPARATED_REMAINDER_MAX`] is payload and is returned to be counted,
///   because a 63-letter group hid behind the allowance the same day. A second
///   short failing token does not free the line when the digit-bearing groups
///   are payload-scale and dominate it: at least two groups of
///   [`BARE_B64_GROUP_MIN`] characters or more, or a run of
///   [`SUB32_RUN_GROUPS`] consecutive shorter groups (100 31-character groups
///   plus `aa bb` charged zero while only the floor counted, 2026-12-11 r17),
///   [`SEPARATED_PAYLOAD_MIN`] characters in all, and as many characters as
///   the long failing groups and short failing tokens together — otherwise a
///   sentence's words and names outweigh its few digit-bearing runs. Words end
///   the run, so three identifiers of 17, 23 and 31 characters with two short
///   words stay free. That closed 44 62-character groups plus `weY= aa` (51 KB
///   over 25 lines) on 2026-12-11 r14, while three identifiers of 17, 23 and
///   33 characters stay free (2026-12-11 r16). A decimal list has no letter
///   and prose has no digit, so neither matches.
///   A bare dump line with no quote at all (an `xxd` file saved as text), or
///   beside a literal on the same line, is read with the
///   literal interiors masked ([`bare_dump_bytes`]); bare whitespace-separated
///   base64 groups below the whole-file floor are read the same way
///   ([`bare_separated_byte_count`]);
/// * a line that is one standard payload run. A one-character run counts one
///   byte; a longer one counts only when it holds a digit. The digit rule is
///   deliberate: it charges a digit-bearing name such as
///   `D3D12CreateDevice` (12 bytes) on purpose. A random base64 payload is
///   about a sixth digits, so its chunks still add up: the same 30,000 bytes
///   split into 1-, 2- or 63-character literals counts 40,000, 18,750 or
///   29,841 bytes across the two budgets, each of which is 1,024 bytes;
/// * a base64url line ([`is_b64_char`]): a run with `-` or `_` of 64
///   characters or more counts directly (a long base64url literal); a shorter
///   run counts when it holds a `-` and both cases (`bc6-ep0-ix0` is
///   lowercase, a name; a random chunk is mixed), or when it is at least
///   [`SHORT_B64URL_FLOOR`] characters and holds `_` (640 lines of 62 `A`s
///   and an `_` carried 30,240 bytes on 2026-12-11). Below that floor `_`
///   cannot mark a run: `s_add_u32` and `IID_...` are identifiers, and this
///   tree has thousands of them;
/// * a run of two or more letter-only literal lines, of two characters or
///   more: a digit-free base64 payload is letters, like a name, but a split
///   payload is a list of them and a lone name is not a group. The chunks may
///   be separated by up to [`MAX_LITERAL_GAP`] bytes of code: whitespace and
///   comments do not count, because padding with either was the shape that hid
///   a split. A second pass admits identifier text as padding too, but only
///   for chunks of [`PAYLOAD_LETTER_MIN`] characters or more whose line
///   permits it: a 32-character
///   const name between two 32-character chunks hid the split on 2026-12-10,
///   while the short names that fill ordinary source stay free. A group is
///   qualified by all its eligible members, and only the uncharged ones are
///   charged: filtering the charged chunks out before the two-member test let
///   an already-charged pair hide a third chunk (2026-12-11). One-character
///   runs are already counted above.
///   An all-letter literal token longer than [`PAYLOAD_LETTER_MIN`] is a
///   chunk whatever token follows it — a word (`foo`, `alone`), a letter-only
///   hex word (`abcdef`), punctuation (`!`), a digit-only token (`12`), a
///   short hex run (`a1 b1 11 22`), or nothing at all — and punctuation
///   stuck to its edge is a separator, not part of it, so `"<chunk>!"`,
///   `"<chunk>."` and `"<chunk>="` hold one chunk each and a 63-letter chunk
///   behind any of them is charged in full: 128 lines charge 6,016 bytes, the
///   13-letter variant 1,152 (2026-12-11 r17 rounds 5-7). The unit is the
///   token's core, so the letters inside `data1` or a hex group do not count
///   and identifier prose (`A0xxx ... and ...`) stays free. Such a chunk
///   carries a flag: identifier text may pad it when its line is
///   payload-like — no token whose core carries real code punctuation, as
///   the decoy fixtures are — or holds a hex token, so neither a decoy word
///   list nor an attached tail nor a short non-word decoy can push the
///   strict gap past 32: `"<chunk> abcdef abcdef abc"` measures a 35-byte
///   gap and still charges, and the same pad behind `!`, `.`, `=`, `9`,
///   `_a`, `_name` or `zz9` charges too (2026-12-11 r17 rounds 7-7b). An
///   ordinary string full of HLSL type names is not read as a split
///   payload: digits and `_` alone are payload filler, while `register(t0)`
///   or `piece's` is source (`host.rs` measures 987 bytes under the final
///   rule and 1,027 under a forced flag, 3 over the budget; `diff_tests.rs`
///   385 and 397; `xboxbvh.rs` 952 either way; 2026-12-11 r17 rounds 7-7b).
///
/// Digits inside a code file's string literal are numeric payload, read with
/// the same separator rules as [`numeric_runs`]: a quoted list of 4,096
/// decimal byte values counted zero until 2026-12-11. Markdown prose and
/// line-local prose files are still skipped, so a documentation sample of
/// 1,030 digits stays free.
///
/// Measured over the tree on 2026-12-11 (r17 round 7b), outside the seven
/// BCPack goldens (whose whole-file hex budget is waived), the enforced
/// per-file sums (`short + whole-file`) are at most 494 hex bytes and 1,017
/// base64 bytes: the hex maximum is in
/// `lvinux-shader/src/emit/lower/analysis.rs`; the base64 maximum is this
/// file's own test module, and the tightest other files are
/// `lvinux-gpu/src/host.rs` at 987 (37 to spare, its HLSL type names),
/// `lvinux-hle/src/modules/xboxbvh.rs` at 952 (72 to spare, its digit-bearing
/// C++ mangled export names, charged like any digit-bearing name) and
/// `lvinux-shader/src/emit/lower.rs` at 951. `measure_tree_maxima` prints
/// both enforced sums. The largest golden is bc6 (315,999 bytes:
/// 111,127 whole-file hex bytes plus 32 short-literal). bc5 (192,975 bytes)
/// has the largest short-literal component: 2,010 hex bytes, over 82,799
/// whole-file hex bytes, 84,809 in all.
fn quoted_short_byte_count_kind(kind: Kind, content: &[u8]) -> (usize, usize) {
    let scan = scan(kind, content);
    let mut hex = 0;
    let mut base64 = 0;
    // Letter-only runs of two or more characters that are a literal line's
    // whole content, in file order: (start, end).
    let mut letters: Vec<(usize, usize)> = Vec::new();
    // All-letter literal tokens longer than the payload floor, whatever token
    // (if any) follows them on the line, and whether the line also carries a
    // hex token (the flag the identifier-padding pass needs).
    let mut long_tokens: Vec<(usize, usize, bool)> = Vec::new();
    for &(start, end) in &scan.literals {
        for (line_start, line_end) in literal_lines(content, start, end) {
            let line = &content[line_start..line_end];
            let trimmed = line.trim_ascii();
            if trimmed.is_empty() {
                continue;
            }
            let offset = line_start + (line.len() - line.trim_ascii_start().len());
            // An all-letter token longer than the payload floor is a letter
            // chunk wherever it sits on a literal line, and the token class
            // beside it — a word (`foo`, `alone`), a letter-only hex word
            // (`abcdef`), punctuation (`!`), a digit-only token (`12`), a
            // short hex run (`a1 b1 11 22`), or nothing at all — decides only
            // how the line is read, never whether the chunk is. Without this
            // rule a 63-letter chunk followed by `foo` was charged by neither
            // the dump reader (no run to read) nor the separated reader (one
            // group) nor the whole-line readers (the interior holds a space),
            // so 128 lines carried 6,016 bytes free, and any short decoy
            // (`foo`, `zz`, `!`, `abcdef abcdef`, `alone`, `12`, or nothing)
            // freed the same payload (2026-12-11 r17 rounds 5-7). The unit is
            // the token's core — punctuation at its edge stripped, never a
            // stretch taken out of the middle — so the letters of `data1` or
            // of a hex group belong to that token and do not count, and
            // identifier prose (`A0xxx ... and ...`) stays free. A token of
            // exactly the floor length stays a label (`contentsdump`).
            let mut cursor = 0;
            let mut line_chunks: Vec<(usize, usize)> = Vec::new();
            let mut has_hex_run = false;
            let mut payload_like = true;
            while cursor < trimmed.len() {
                let separator = |b: u8| b.is_ascii_whitespace() || b == b',' || b == b';';
                while cursor < trimmed.len() && separator(trimmed[cursor]) {
                    cursor += 1;
                }
                let start = cursor;
                while cursor < trimmed.len() && !separator(trimmed[cursor]) {
                    cursor += 1;
                }
                let token = &trimmed[start..cursor];
                // Punctuation stuck to a token's edge is a separator, not
                // part of the payload: `"<chunk>!"`, `"<chunk>."` and
                // `"<chunk>="` hold one chunk each, exactly as the
                // separated-groups reader strips punctuation at a group's
                // edge (2026-12-11 r17 round 7). `_` is an identifier
                // character and stays inside the token, so `_name` is not a
                // chunk; the unit is still the whole token, not an alphabetic
                // stretch of one.
                let edge = |b: u8| !b.is_ascii_alphanumeric() && b != b'_';
                let mut from = 0;
                let mut to = token.len();
                while from < to && edge(token[from]) {
                    from += 1;
                }
                while to > from && edge(token[to - 1]) {
                    to -= 1;
                }
                let core = &token[from..to];
                if core.len() > PAYLOAD_LETTER_MIN && core.iter().all(u8::is_ascii_alphabetic) {
                    line_chunks.push((offset + start + from, offset + start + to));
                }
                // Source evidence is real code punctuation inside the token's
                // core (`register(t0)`, `piece's`), not the mere presence of a
                // digit or `_`: testing the raw token made `<chunk>!` and the
                // filler tokens `9`, `_a`, `_name` and `zz9` break the line
                // flag, and appending a long word pad then freed the chunk
                // (2026-12-11 r17 round 7b). Digits and `_` alone are payload
                // filler and leave the line payload-like.
                let code = core
                    .iter()
                    .any(|b| !b.is_ascii_alphanumeric() && *b != b'_');
                if code {
                    payload_like = false;
                }
                // A hex token in the core, so `a1!` counts like `a1`.
                if core.len() >= 2
                    && core.iter().all(u8::is_ascii_hexdigit)
                    && core.iter().any(u8::is_ascii_digit)
                {
                    has_hex_run = true;
                }
            }
            // A chunk on a payload-like line — no token whose core carries
            // real code punctuation, or a line that carries hex payload —
            // may be padded with identifier text as well; a decoy word list,
            // an attached tail (`<chunk>!`) or a filler token (`9`, `_a`,
            // `_name`, `zz9`) therefore cannot push the strict gap past 32
            // (`<chunk> abcdef abcdef abc` measures a 35-byte gap and still
            // charges, 2026-12-11 r17 rounds 7-7b). A chunk on a
            // source-looking line (an HLSL declaration, a message) is read
            // with the strict gap only. Forcing this flag true put `host.rs`
            // at 1,027 bytes (3 over the 1,024 budget), `diff_tests.rs` at
            // 397 and `xboxbvh.rs` at 952; the flag keeps them at 987, 385
            // and 952 (measured 2026-12-11 r17 round 7b).
            let padded = payload_like || has_hex_run;
            long_tokens.extend(line_chunks.into_iter().map(|span| (span.0, span.1, padded)));
            // A line can be both a dump (a hex run at its end) and a payload
            // line (digit-bearing groups separated by whitespace); the two
            // shapes share the line, so it is charged once, as whichever
            // reading carries more. A real 4-digit `xxd` line charges 4,096
            // bytes as a dump and 3,584 as separated groups, while `ww <3 x
            // 31-char groups> a1 b2 c3 d4 aa bb` charges 6 as a dump and 75 as
            // a payload line (2026-12-11 r17 round 2). Reading the larger
            // never double-counts and never lets one reading hide the other.
            let dump = dump_line_bytes(trimmed, false);
            if let Some(groups) = separated_payload_groups(trimmed, offset) {
                let mut sep_hex = 0;
                let mut sep_base64 = 0;
                let mut sep_letters = Vec::new();
                for (group_start, group_len) in groups {
                    // A group at the whole-file floor is already counted
                    // there; charging it again would double the payload.
                    if group_len < BASE64_RUN_MIN {
                        classify_run(
                            &content[group_start..group_start + group_len],
                            (group_start, group_start + group_len),
                            &mut sep_hex,
                            &mut sep_base64,
                            &mut sep_letters,
                        );
                    }
                }
                if dump.is_none_or(|bytes| sep_hex + sep_base64 > bytes) {
                    hex += sep_hex;
                    base64 += sep_base64;
                    letters.append(&mut sep_letters);
                    continue;
                }
            }
            if let Some(bytes) = dump {
                // A dump is the whole line, not one payload run; its groups
                // must not be charged a second time.
                hex += bytes;
                continue;
            }
            if trimmed.iter().all(|b| is_payload(*b)) {
                if trimmed.len() < BASE64_RUN_MIN {
                    classify_run(
                        trimmed,
                        (offset, offset + trimmed.len()),
                        &mut hex,
                        &mut base64,
                        &mut letters,
                    );
                }
                continue;
            }
            if trimmed.len() < 2 || !trimmed.iter().all(|b| is_b64_char(*b)) {
                continue;
            }
            if trimmed.len() >= BASE64_RUN_MIN {
                if trimmed.contains(&b'-') || trimmed.contains(&b'_') {
                    base64 += trimmed.len() * 3 / 4;
                }
            } else if trimmed.len() >= SHORT_B64URL_FLOOR && trimmed.contains(&b'_') {
                // At 32 characters a quoted base64url line with `_` is
                // payload-scale even without `-` or mixed case: 640 lines of
                // 62 `A`s and an `_` carried 30,240 bytes (2026-12-11).
                base64 += trimmed.len() * 3 / 4;
            } else if trimmed.contains(&b'-')
                && trimmed.iter().any(u8::is_ascii_uppercase)
                && trimmed.iter().any(u8::is_ascii_lowercase)
            {
                base64 += trimmed.len() * 3 / 4;
            }
        }
    }
    // Classic runs and scanned long tokens are one list of letter chunks: the
    // scanned ones carry whether identifier text may pad them as well. A span
    // found by both is one chunk with either flag — sorting brings the
    // identical spans together and the merge ORs their flags — so no chunk is
    // charged twice (2026-12-11 r17 rounds 5 and 6).
    let mut spans: Vec<(usize, usize, bool)> = letters
        .drain(..)
        .map(|(start, end)| (start, end, true))
        .collect();
    spans.extend(long_tokens.iter().copied());
    spans.sort_unstable();
    // `dedup_by` passes the later element first; the earlier one is kept, so
    // the flag is merged into it.
    spans.dedup_by(|later, kept| {
        if later.0 == kept.0 && later.1 == kept.1 {
            kept.2 |= later.2;
            true
        } else {
            false
        }
    });
    group_letter_runs(content, &spans, &scan.comments, &mut hex, &mut base64);
    // A dump saved as bare text has no quote to find: 2 KB of `xxd` output in
    // a .txt passed every check on 2026-12-10.
    hex += bare_dump_bytes(content, &scan.literals);
    // The same for a base64 payload as bare whitespace-separated groups: no
    // quote anywhere, every group under the whole-file floor, 4,725 bytes in
    // a .txt or a comment counted zero (2026-12-11 r14).
    base64 += bare_separated_byte_count(
        content,
        &scan.literals,
        matches!(kind, Kind::Markdown | Kind::LineLocal),
    );
    (hex, base64)
}

/// A line made only of two or more payload groups separated by whitespace,
/// commas or semicolons, each group two or more characters and each holding
/// both a digit and a letter (trailing base64 `=` padding ignored). This is
/// the shape a payload takes when it is split inside one literal:
/// `"<62 chars> <62 chars> ..."`. A decimal list (`"42, 42, ..."`) has no
/// letter, prose has no digit, and a lone name has no second group, so none of
/// them matches. A group is a maximal run of payload characters, base64url's
/// `-` and `_` included ([`is_b64_char`]); punctuation beside it or standing
/// alone is not a group. Returns each group's file offset and length.
fn separated_payload_groups(line: &[u8], base: usize) -> Option<Vec<(usize, usize)>> {
    let mut groups = Vec::new();
    // The last group of a chunked literal is a remainder: 62-character groups
    // end with a short one (`weY=`), and requiring every group to hold a digit
    // made the whole line free (2026-12-10 `fixture_space_b64.rs`). Up to one
    // short failing group is that remainder, and the line is read as before. A
    // longer failing group is payload and is returned to be counted: 25 lines
    // of a 63-letter group beside `a1 b1` hid 1,575 letters behind the
    // allowance (2026-12-11).
    //
    // More than one short failing token is either junk appended to a payload
    // line or an ordinary line's words. A second `aa` freed 44 62-character
    // groups (2,024 bytes), and 25 such lines carried 51 KB (2026-12-11 r14),
    // so such a line is still a payload line when its digit-bearing groups are
    // payload-scale and dominate: at least two groups of
    // [`BARE_B64_GROUP_MIN`] characters or more, at least
    // [`SEPARATED_PAYLOAD_MIN`] characters in all, and at least as many
    // characters as the long failing groups and short failing tokens
    // together. That charges the chunked line however many short remainders
    // follow it, while a sentence's words and names outweigh its few
    // digit-bearing runs. A group below the floor is not payload-scale on its
    // own: three identifiers of 17, 23 and 33 characters with two short words
    // reached the old 64-character floor and were charged 54 bytes (2026-12-11
    // r16). A run of such groups is: two or more consecutive digit-bearing
    // groups shorter than the floor, carrying 64 characters in all, count
    // without the dominance test, because appending short words must not free
    // a run (100 31-character groups plus 1,551 `aa` words charged zero,
    // 2026-12-11 r17 round 2). The run ends at any word, so the three
    // identifiers stay free at 17, 23 and 31 characters, while 100
    // 31-character groups plus `aa bb` charge 2,300 bytes a line; every run is
    // considered, so a later decoy run with more groups but fewer characters
    // cannot hide an earlier one.
    // A token that is punctuation (`!`, `!!`) is ignored, and punctuation
    // attached to a group (`weY=!`) is not part of it: either freed the whole
    // line on 2026-12-11. Groups are read with base64url's `-` and `_` as
    // payload characters; with only [`is_payload`], 100 space-separated
    // base64url groups counted zero the same day.
    let mut short_failures = 0;
    let mut short_chars = 0;
    let mut payload_groups = 0;
    let mut payload_chars = 0;
    let mut long_chars = 0;
    // Consecutive qualifying groups of any length, the sub-32 run rule: a word
    // (a short failure or a long failing group) ends the run, and every run
    // that reaches the payload floor counts, not just the longest: a decoy run
    // of four 2-character groups hid an earlier three-group 31-character run,
    // and 1,551 `aa` words diluted the dominance term (2026-12-11 r17 round 2).
    let mut run_groups = 0;
    let mut run_chars = 0;
    let mut run_eligible = false;
    let mut start = 0;
    for at in 0..=line.len() {
        let separator = at == line.len()
            || line[at].is_ascii_whitespace()
            || matches!(line[at], b',' | b';');
        if !separator {
            continue;
        }
        if at > start {
            let token = &line[start..at];
            // Read every maximal payload run in the token, so punctuation at
            // either edge is neither a group nor a reason to give up the
            // line.
            let mut run_start = 0;
            while run_start < token.len() {
                let Some(offset) = token[run_start..].iter().position(|b| is_b64_char(*b)) else {
                    break;
                };
                let from = run_start + offset;
                let len = token[from..]
                    .iter()
                    .take_while(|b| is_b64_char(**b))
                    .count();
                let group = &token[from..from + len];
                if group.len() >= 2 {
                    let mut body = group;
                    while body.last() == Some(&b'=') {
                        body = &body[..body.len() - 1];
                    }
                    let qualifies = body.iter().any(u8::is_ascii_digit)
                        && body.iter().any(u8::is_ascii_alphabetic);
                    if qualifies {
                        // Only a group at the bare-group floor is
                        // payload-scale: an ordinary literal's identifiers
                        // (17, 23 and 33 characters with two short words)
                        // reached the old 64-character dominance floor and
                        // were charged 54 bytes (2026-12-11 r16). Shorter
                        // groups are names in quoted text as well as in bare
                        // text.
                        if len >= BARE_B64_GROUP_MIN {
                            payload_groups += 1;
                            payload_chars += len;
                        }
                        run_groups += 1;
                        run_chars += len;
                        run_eligible |=
                            run_groups >= SUB32_RUN_GROUPS && run_chars >= SEPARATED_PAYLOAD_MIN;
                        groups.push((base + start + from, len));
                    } else if body.len() > SEPARATED_REMAINDER_MAX {
                        long_chars += len;
                        run_groups = 0;
                        run_chars = 0;
                        groups.push((base + start + from, len));
                    } else {
                        short_failures += 1;
                        short_chars += len;
                        run_groups = 0;
                        run_chars = 0;
                    }
                }
                run_start = from + len;
            }
        }
        start = at + 1;
    }
    let payload_line = short_failures <= 1
        || (payload_groups >= 2
            && payload_chars >= SEPARATED_PAYLOAD_MIN
            && payload_chars >= long_chars + short_chars)
        || run_eligible;
    (groups.len() >= 2 && payload_line).then_some(groups)
}

/// Bytes in dump lines outside every literal. A dump written as bare text has
/// no quote anywhere, so the literal readers never see it (2026-12-10: 2 KB
/// passed in a .txt). Leaving whole lines that hold a literal to the literal
/// path was wrong: that path reads only the literal's own interior, so a real
/// xxd dump in a `.txt` whose ASCII gutter holds two `0x22` bytes per line
/// paired the gutter quotes into a "literal" and counted zero, and so did 128
/// lines of `let s = "x"; <16 hex groups>` (2026-12-11 r14). The line is read
/// with its literal interiors masked instead, so the dump beside a literal is
/// seen and a dump inside one is not counted twice.
///
/// One mask pass replaces scanning every literal for every line, which was
/// quadratic in the number of literals: 4 MiB of one literal per line took
/// 10.6 s and grew about 3.5x per doubling (2026-12-11 r14).
fn bare_dump_bytes(content: &[u8], literals: &[(usize, usize)]) -> usize {
    let masked = mask_literals(content, literals, b' ');
    let mut total = 0;
    let mut line_start = 0;
    while line_start < masked.len() {
        let line_end = masked[line_start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(masked.len(), |p| line_start + p);
        let trimmed = masked[line_start..line_end].trim_ascii();
        if let Some(bytes) = dump_line_bytes(trimmed, true) {
            total += bytes;
        }
        if line_end == masked.len() {
            break;
        }
        line_start = line_end + 1;
    }
    total
}

/// A copy of `content` with every literal interior replaced by `fill`. The
/// bare readers use it to see, in one pass, the text no literal covers.
fn mask_literals(content: &[u8], literals: &[(usize, usize)], fill: u8) -> Vec<u8> {
    let mut masked = content.to_vec();
    for &(start, end) in literals {
        masked[start..end].fill(fill);
    }
    masked
}

/// Bytes that bare whitespace-separated base64 groups decode to, outside every
/// literal. A run of [`BARE_B64_GROUP_MIN`]..[`BASE64_RUN_MIN`] characters is
/// below the whole-file floor, and with no quote to bound it nothing counted
/// it: 6,399 characters (4,725 bytes) of 63-character groups counted zero in
/// a `.txt` list and in a `//` comment (2026-12-11 r14). A group is a maximal
/// run of [`is_b64_char`] characters that holds both a digit and a letter and
/// is not all-hex (the whole-file hex counter owns those); groups are one
/// block across whitespace, and in a prose file ([`Kind::Markdown`],
/// [`Kind::LineLocal`]) across commas and semicolons as well. A code file's
/// comma separates arguments, so joining it charged `host.rs`'s identifiers.
/// A run of slashes (a `//` comment marker) is a separator in every kind, not
/// a group, because it is itself a base64 run and otherwise flushed the block
/// at every line start. Without those, 100 lines of `// <63-char group>` and
/// a comma-separated `.txt` list charged zero (2026-12-11 r16). A block counts
/// when it holds at least two
/// groups and 64 characters in all — two digit-bearing identifiers on an
/// ordinary line stay free while each is shorter than [`BARE_B64_GROUP_MIN`],
/// and two adjacent identifiers of 32 to 63 characters are charged. A run of
/// two or more consecutive shorter groups counts the same way, across lines as
/// well as within one, because 100 31-character groups a line (46,500 bytes
/// over 20 lines) charged zero while only the 32-character floor was read, and
/// 45 lines of a single 31-character group (1,046 bytes) reset at every
/// newline (2026-12-11 r17 and round 2); a word ends the run, so ordinary
/// identifiers stay free. A run at
/// [`BASE64_RUN_MIN`] or above is already counted by [`base64_byte_count`].
/// Literal interiors are masked with a sentinel that is neither a payload
/// character nor whitespace, so a quoted group is never charged twice and a
/// group cannot span a literal.
fn bare_separated_byte_count(content: &[u8], literals: &[(usize, usize)], prose: bool) -> usize {
    let masked = mask_literals(content, literals, 0x01);
    let mut total = 0;
    let mut groups = 0;
    let mut chars = 0;
    // Consecutive sub-32 qualifying groups: a word ends the run, while
    // whitespace, newlines included, continues it, so 45 lines of one
    // 31-character group charge 1,046 bytes (2026-12-11 r17 round 2).
    let mut small_groups = 0;
    let mut small_chars = 0;
    let mut prev_end = 0;
    let mut i = 0;
    while i < masked.len() {
        if !is_b64_char(masked[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < masked.len() && is_b64_char(masked[i]) {
            i += 1;
        }
        // Groups are one block across whitespace, and in a prose file across
        // commas and semicolons too: a comma-separated list in a `.txt`
        // flushed every group to a block of one, which charged zero
        // (2026-12-11 r16). In a code file a comma separates arguments, so
        // joining across it charged 360 bytes of `host.rs`'s digit-bearing
        // identifiers and tipped that file's budget (2026-12-11 r16).
        let gap = &masked[prev_end..start];
        let continues = gap
            .iter()
            .all(|b| b.is_ascii_whitespace() || (prose && matches!(b, b',' | b';')));
        if !continues {
            total += bare_group_total(groups, chars);
            groups = 0;
            chars = 0;
        }
        if !continues {
            total += bare_short_total(small_groups, small_chars);
            small_groups = 0;
            small_chars = 0;
        }
        let run = &masked[start..i];
        // A run of slashes is a comment marker (`//`, `///`), not a group: it
        // is itself a base64 run, so it flushed the block at every line start
        // and 100 lines of `// <63-char group>` charged zero (2026-12-11
        // r16). It cannot qualify (it holds no digit or letter), so skipping
        // it loses nothing; a run at the whole-file floor is already counted
        // by [`base64_byte_count`].
        if run.iter().all(|b| *b == b'/') {
            prev_end = i;
            continue;
        }
        let mut body = run;
        while body.last() == Some(&b'=') {
            body = &body[..body.len() - 1];
        }
        let hex = run.iter().all(u8::is_ascii_hexdigit);
        let digit = body.iter().any(u8::is_ascii_digit);
        let letter = body.iter().any(u8::is_ascii_alphabetic);
        let qualifies = (BARE_B64_GROUP_MIN..BASE64_RUN_MIN).contains(&run.len())
            && !hex
            && digit
            && letter;
        let small = !qualifies && (2..BARE_B64_GROUP_MIN).contains(&run.len()) && !hex && digit && letter;
        if qualifies {
            groups += 1;
            chars += run.len();
            // A payload-scale group ends the sub-32 run; its bytes are the
            // block's to count, never both.
            total += bare_short_total(small_groups, small_chars);
            small_groups = 0;
            small_chars = 0;
        } else if small {
            small_groups += 1;
            small_chars += run.len();
            total += bare_group_total(groups, chars);
            groups = 0;
            chars = 0;
        } else {
            total += bare_group_total(groups, chars);
            groups = 0;
            chars = 0;
            total += bare_short_total(small_groups, small_chars);
            small_groups = 0;
            small_chars = 0;
        }
        prev_end = i;
    }
    total + bare_group_total(groups, chars) + bare_short_total(small_groups, small_chars)
}

/// Bytes one whitespace-separated block of bare base64 groups carries: at
/// least two groups, and at least one whole-file run (64 characters) in all.
fn bare_group_total(groups: usize, chars: usize) -> usize {
    if groups >= 2 && chars >= BASE64_RUN_MIN {
        chars * 3 / 4
    } else {
        0
    }
}

/// Bytes one run of consecutive sub-32 groups carries: at least
/// [`SUB32_RUN_GROUPS`] groups and one whole-file run ([`BASE64_RUN_MIN`]
/// characters) in all. A word ends the run, and whitespace continues it across
/// lines, so three identifiers of 17, 23 and 31 characters with two short
/// words stay free while 100 31-character groups charge 2,325 bytes a line
/// (46,500 over 20 lines) and 45 single-group lines charge 1,046
/// (2026-12-11 r17 and round 2).
fn bare_short_total(groups: usize, chars: usize) -> usize {
    if groups >= SUB32_RUN_GROUPS && chars >= BASE64_RUN_MIN {
        chars * 3 / 4
    } else {
        0
    }
}

/// The same count for a Rust file: the tests build Rust shapes.
#[cfg(test)]
fn quoted_short_byte_count(content: &[u8]) -> (usize, usize) {
    quoted_short_byte_count_kind(Kind::Rust, content)
}

/// Counts one line that is a whole standard payload run (no `-` or `_`).
fn classify_run(
    run: &[u8],
    span: (usize, usize),
    hex: &mut usize,
    base64: &mut usize,
    letters: &mut Vec<(usize, usize)>,
) {
    let len = run.len();
    if len >= 2 && run.iter().all(u8::is_ascii_alphabetic) {
        letters.push(span);
    } else if run.iter().all(u8::is_ascii_hexdigit) {
        // At [`HEX_TEXT_RUN_FLOOR`] and above the run is one payload run to
        // [`hex_byte_count`], which counts its bytes; charging it here too
        // doubled a file of 64-character groups (2026-12-11).
        if len < HEX_TEXT_RUN_FLOOR && (len == 1 || run.iter().any(u8::is_ascii_digit)) {
            *hex += (len / 2).max(1);
        }
    } else if len == 1 || run.iter().any(u8::is_ascii_digit) {
        *base64 += (len * 3 / 4).max(1);
    }
}

/// A letter-only literal chunk shorter than this is a name; at or above it,
/// it is payload-scale, and identifier text between chunks is the attacker's
/// free padding (2026-12-10). Below it, only genuine code bounds a group, so
/// the names that fill ordinary source stay free. Twelve keeps the tree's
/// busiest naming file (`lvinux-gpu/src/list.rs`, 904 short-literal base64
/// bytes at this cutoff) far clear of the 1,024-byte budget; the reviewer's
/// identifier-padded split uses 32-character chunks. The tightest file is
/// this file's own test module, at 1,017 enforced base64 bytes (7 to spare);
/// outside it, `lvinux-gpu/src/host.rs` is tightest at 987 short-literal plus
/// 0 whole-file bytes, 987/1,024 with 37 bytes to spare, then
/// `lvinux-hle/src/modules/xboxbvh.rs` at 952 (72 to spare) (measured
/// 2026-12-11 r17 round 7b).
const PAYLOAD_LETTER_MIN: usize = 12;

/// Charges groups of two or more letter-only chunks separated by at most
/// [`MAX_LITERAL_GAP`] bytes of code. Whitespace and comments are padding, not
/// code. A lone name is a group of one and costs nothing.
///
/// Run twice. First with code counted the ordinary way, which catches a
/// payload split contiguously however short its chunks are. Then with
/// identifier text as padding and only [`PAYLOAD_LETTER_MIN`]-character chunks
/// eligible, which catches the same payload split across long const names
/// (the 2026-12-10 `zz-policy-r10-gap.rs` shape); a literal charged once is
/// not charged again. The second pass also needs the chunk's own flag: a
/// scanned long token may use identifier padding only when its line is
/// payload-like or carries a hex token, so an ordinary string full of type
/// names is not read as a split payload (2026-12-11 r17 rounds 6-7).
fn group_letter_runs(
    content: &[u8],
    letters: &[(usize, usize, bool)],
    comments: &[(usize, usize)],
    hex: &mut usize,
    base64: &mut usize,
) {
    let mut charged = vec![false; letters.len()];
    charge_letter_groups(content, letters, comments, &mut charged, false, hex, base64);
    charge_letter_groups(content, letters, comments, &mut charged, true, hex, base64);
}

/// One pass of [`group_letter_runs`]. `payload_scale` selects the second pass:
/// only chunks of [`PAYLOAD_LETTER_MIN`] characters or more whose flag allows
/// identifier padding are grouped, and identifier characters count as padding
/// rather than code.
fn charge_letter_groups(
    content: &[u8],
    letters: &[(usize, usize, bool)],
    comments: &[(usize, usize)],
    charged: &mut [bool],
    payload_scale: bool,
    hex: &mut usize,
    base64: &mut usize,
) {
    let eligible: Vec<usize> = (0..letters.len())
        .filter(|&i| {
            !payload_scale
                || (letters[i].1 - letters[i].0 >= PAYLOAD_LETTER_MIN && letters[i].2)
        })
        .collect();
    let mut at = 0;
    while at < eligible.len() {
        let mut end = at + 1;
        while end < eligible.len()
            && padding_between(
                content,
                letters[eligible[end - 1]].1,
                letters[eligible[end]].0,
                comments,
                payload_scale,
            ) <= MAX_LITERAL_GAP
        {
            end += 1;
        }
        // A group qualifies by its whole membership, not by its uncharged
        // remainder: filtering the charged chunks out first left a third
        // member alone whenever the first two had already been charged, and
        // 22 sections of two 12-letter constants hid a 63-letter constant
        // that way (2026-12-11). A chunk already charged still costs nothing
        // twice.
        let group = &eligible[at..end];
        if group.len() >= 2 {
            for &i in group {
                if charged[i] {
                    continue;
                }
                let (start, stop, _) = letters[i];
                let len = stop - start;
                if content[start..stop].iter().all(u8::is_ascii_hexdigit) {
                    *hex += (len / 2).max(1);
                } else {
                    *base64 += (len * 3 / 4).max(1);
                }
                charged[i] = true;
            }
        }
        at = end;
    }
}

/// Non-padding bytes between two literal interiors: whitespace and comments
/// are padding, everything else (quotes, commas, operators) is code. With
/// `ignore_identifiers`, identifier characters are padding too: a 64-character
/// const name between two payload-scale chunks splits them as effectively as a
/// comment did (2026-12-10).
fn padding_between(
    content: &[u8],
    from: usize,
    to: usize,
    comments: &[(usize, usize)],
    ignore_identifiers: bool,
) -> usize {
    if from >= to {
        return 0;
    }
    let padding = |b: &u8| {
        b.is_ascii_whitespace()
            || (ignore_identifiers && (b.is_ascii_alphanumeric() || *b == b'_'))
    };
    let mut count = 0;
    let mut i = from;
    let mut ci = comments.partition_point(|&(_, end)| end <= from);
    while i < to {
        if let Some(&(start, end)) = comments.get(ci) {
            if start > i {
                let stop = start.min(to);
                count += content[i..stop].iter().filter(|b| !padding(b)).count();
                i = stop;
                continue;
            }
            i = end.max(i);
            ci += 1;
            continue;
        }
        count += content[i..to].iter().filter(|b| !padding(b)).count();
        i = to;
    }
    count
}

/// Whether `path` is one of the repository's own lockfiles: the root one and
/// the standalone fixture crate's. A vendored `Cargo.lock` somewhere deeper is
/// not one of ours, and its checksum-shaped 64-character runs count.
fn is_repo_lockfile(path: &str) -> bool {
    matches!(path, "Cargo.lock" | "tests/fixtures/hle-probe/Cargo.lock")
}

/// Bytes that all-hex runs of [`HEX_TEXT_RUN_FLOOR`] characters or longer
/// decode to, summed over the file. `base64_byte_count` leaves them out as
/// hashes; a payload split into 512-character literals, into 64-character
/// ones that sit exactly at the per-run limit, or into bare 63-character
/// lines lands here, where the total gives it away. A 64-character run is a
/// hash only in a repository lockfile's `checksum = "..."` values
/// ([`is_repo_lockfile`]). Digits are hex digits too, so a long decimal run
/// counts here as well as toward [`MAX_NUMERIC_TOTAL`]; that is what refused
/// a file of 511-digit decimal literals on 2026-12-11.
fn hex_byte_count(path: &str, content: &[u8]) -> usize {
    let lockfile = is_repo_lockfile(path);
    let mut total = 0;
    let mut i = 0;
    while i < content.len() {
        if !is_payload(content[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < content.len() && is_payload(content[i]) {
            i += 1;
        }
        let run = &content[start..i];
        if run.len() < HEX_TEXT_RUN_FLOOR || !run.iter().all(u8::is_ascii_hexdigit) {
            continue;
        }
        if lockfile && run.len() == BASE64_RUN_MIN && is_checksum_value(content, start) {
            continue;
        }
        total += run.len() / 2;
    }
    total
}

/// Whether the all-hex run at `start` is the value on a `checksum = "..."`
/// line: from the line's start to the run, the text is `checksum`, `=`, and
/// the opening quote, with whitespace allowed around `=`.
fn is_checksum_value(content: &[u8], start: usize) -> bool {
    let before = &content[..start];
    let line_start = before.iter().rposition(|&b| b == b'\n').map_or(0, |nl| nl + 1);
    let line = &before[line_start..];
    let Some(quote) = line.iter().rposition(|&b| b == b'"') else {
        return false;
    };
    let head = line[..quote].trim_ascii_end();
    let Some(eq) = head.iter().rposition(|&b| b == b'=') else {
        return false;
    };
    head[..eq].trim_ascii_end() == b"checksum".as_slice()
}

/// One run of `\xNN` escapes or `0x` literals: its hex-digit count, and how
/// many of those digits came from `0x` literals rather than `\x` escapes.
/// The split matters because one `\x00` in an otherwise-`0x` array used to
/// clear the whole run from the whole-file `0x` total (2026-12-11 review),
/// letting 17 mixed arrays carry 4,335 bytes.
struct HexLiteralRun {
    digits: usize,
    zero_x: usize,
}

/// The runs of `\xNN` escapes and `0x` literals with only commas, whitespace,
/// backslashes, or the value-joining operators `+`, `|`, `&` and `^` between
/// them: a byte string, an `xxd -i` array, or a chain of literals, which
/// [`longest_encoded_run`] sees as many 3- or 4-character runs. The operators
/// are separators a split payload uses (`0x12 + 0x34`): without them, 1,030
/// eight-digit literals joined by `+` were 1,030 runs under the 32-digit
/// whole-file floor and carried 4,120 bytes (2026-12-11).
///
/// A block comment is padding: its text is skipped, but it does not break a
/// run (a `/*pad*/` between two `0x` bytes was the 2026-12-10 shape, and a
/// 4,096-byte array padded that way counted zero). A line comment and a
/// Markdown prose span break the run: a line comment runs to the newline, so
/// what follows it is a new line of source, and treating it as padding joined
/// the per-line instruction vectors of `lvinux-shader/src/resource.rs` into a
/// 632-digit run that the 512-digit limit would refuse. Anything else breaks a
/// run.
fn hex_literal_runs(kind: Kind, content: &[u8]) -> Vec<HexLiteralRun> {
    let scan = scan(kind, content);
    let mut comments = scan.comments;
    comments.sort_unstable();
    let mut prose = scan.prose;
    prose.sort_unstable();
    let mut runs = Vec::new();
    let (mut comment_at, mut prose_at) = (0, 0);
    let (mut i, mut run, mut zero_x) = (0, 0, 0);
    while i < content.len() {
        while comment_at < comments.len() && comments[comment_at].1 <= i {
            comment_at += 1;
        }
        if let Some(&(start, end)) = comments.get(comment_at)
            && start <= i
        {
            if !is_block_comment(content, start) {
                flush_hex_run(&mut runs, &mut run, &mut zero_x);
            }
            // A block comment is padding: skip its text, keep the run.
            i = end;
            continue;
        }
        while prose_at < prose.len() && prose[prose_at].1 <= i {
            prose_at += 1;
        }
        if let Some(&(start, end)) = prose.get(prose_at)
            && start <= i
        {
            flush_hex_run(&mut runs, &mut run, &mut zero_x);
            i = end;
            continue;
        }
        match &content[i..] {
            [b'\\' | b'0', b'x' | b'X', rest @ ..] => {
                let is_0x = content[i] == b'0';
                let len = rest
                    .iter()
                    .take_while(|b| b.is_ascii_hexdigit() || **b == b'_')
                    .count();
                let digits = rest[..len].iter().filter(|b| b.is_ascii_hexdigit()).count();
                run += digits;
                // A `\xNN` escape is escaped text, not `0x` literal data, but
                // it must not take its neighbours' `0x` digits out of the
                // whole-file total with it.
                if is_0x {
                    zero_x += digits;
                }
                // Skip a type suffix such as `u8` or `u32`.
                let suffix = rest[len..]
                    .iter()
                    .take_while(|b| b.is_ascii_alphanumeric())
                    .count();
                i += 2 + len + suffix;
            }
            [b, ..]
                if matches!(b, b',' | b'\\' | b'+' | b'|' | b'&' | b'^')
                    || b.is_ascii_whitespace() =>
            {
                i += 1
            }
            _ => {
                flush_hex_run(&mut runs, &mut run, &mut zero_x);
                i += 1;
            }
        }
    }
    flush_hex_run(&mut runs, &mut run, &mut zero_x);
    runs
}

/// Ends the run in progress, if any.
fn flush_hex_run(runs: &mut Vec<HexLiteralRun>, run: &mut usize, zero_x: &mut usize) {
    if *run > 0 {
        runs.push(HexLiteralRun {
            digits: *run,
            zero_x: *zero_x,
        });
        *run = 0;
        *zero_x = 0;
    }
}

/// Whether the comment span at `start` is a block comment: C-like `/*` or
/// PowerShell `<#`. Every other comment marker runs to the end of its line.
fn is_block_comment(content: &[u8], start: usize) -> bool {
    content[start..].starts_with(b"/*") || content[start..].starts_with(b"<#")
}

/// The longest run of hex literal digits, and the bytes the `0x` digits in
/// payload-scale runs decode to. A run outside [`ZERO_X_TOTAL_FLOOR`]..=
/// [`MAX_ENCODED_RUN`] does not count toward the total: shorter is ordinary
/// code, longer is the per-run check's (or an exception's) business, and
/// counting it here would charge it twice. Only the run's `0x` digits count:
/// a `\xNN` escape belongs to [`MAX_ESCAPED_BYTES`], but its presence must
/// not remove the `0x` bytes beside it from this total (a mixed array hid
/// 4,335 bytes behind one `\x00` on 2026-12-11).
fn hex_literal_profile(kind: Kind, content: &[u8]) -> (usize, usize) {
    let runs = hex_literal_runs(kind, content);
    let longest = runs.iter().map(|r| r.digits).max().unwrap_or(0);
    let total = runs
        .iter()
        .filter(|r| {
            r.zero_x > 0 && (ZERO_X_TOTAL_FLOOR..=MAX_ENCODED_RUN).contains(&r.digits)
        })
        .map(|r| r.zero_x / 2)
        .sum();
    (longest, total)
}

/// The per-run hex count for a Rust file: the tests build Rust shapes.
#[cfg(test)]
fn longest_hex_literal_run(content: &[u8]) -> usize {
    hex_literal_profile(Kind::Rust, content).0
}

/// The lengths of the decimal, binary (`0b`) and octal (`0o`) runs in
/// `content`: a numeric initializer array, the decimal form of `xxd -i`
/// (`[u8; 4096] = [77, 90, ...]`). Commas, semicolons, whitespace,
/// backslashes, a leading sign and a parenthesised single literal (`(77)`) do
/// not break a run, and a comment or Markdown prose span is padding: its text
/// is skipped, but it does not break the run either. A string literal breaks
/// one (its interior is not an initializer), and so does any other byte. `0x`
/// and `\x` forms are left to [`hex_literal_runs`], whose limit is tighter.
fn numeric_runs(kind: Kind, content: &[u8]) -> Vec<usize> {
    let scan = scan(kind, content);
    let mut spans = scan.literals;
    spans.sort_unstable();
    let mut skip = scan.comments;
    skip.extend_from_slice(&scan.prose);
    skip.sort_unstable();
    let mut runs = Vec::new();
    let mut span_at = 0;
    let mut skip_at = 0;
    let mut run = 0;
    let mut i = 0;
    while i < content.len() {
        while skip_at < skip.len() && skip[skip_at].1 <= i {
            skip_at += 1;
        }
        if let Some(&(start, end)) = skip.get(skip_at)
            && start <= i
        {
            // Padding, not code: skip the text, keep the run. A comment's
            // digits are prose, not an initializer, and a comment between two
            // elements must not split them (both were the 2026-12-10 shapes).
            i = end;
            continue;
        }
        while span_at < spans.len() && spans[span_at].1 <= i {
            span_at += 1;
        }
        if let Some(&(start, end)) = spans.get(span_at)
            && start <= i
        {
            if run > 0 {
                runs.push(run);
                run = 0;
            }
            // A quoted decimal list is not an initializer, but its digits are
            // still payload: 4,096 byte values in one string literal counted
            // zero until 2026-12-11. Prose-like files stay excluded, where a
            // documentation sample in quotes is prose, not code.
            if reads_literal_digits(kind) {
                runs.extend(numeric_literal_runs(content, start, end));
            }
            i = end;
            continue;
        }
        if content[i] == b'('
            && let Some((digits, next)) = single_number_paren(content, i)
        {
            run += digits;
            i = next;
            continue;
        }
        // A `\xNN` escape is HexRun's to measure; its hex digits must not
        // also accumulate here.
        if content[i] == b'\\' && matches!(content.get(i + 1), Some(b'x' | b'X')) {
            let mut j = i + 2;
            while content
                .get(j)
                .is_some_and(|b| b.is_ascii_hexdigit() || *b == b'_')
            {
                j += 1;
            }
            while content.get(j).is_some_and(u8::is_ascii_alphanumeric) {
                j += 1;
            }
            i = j;
            continue;
        }
        let (digits, next) = numeric_token(content, i);
        if digits > 0 {
            run += digits;
            i = next;
            continue;
        }
        if next > i {
            // A token this counter leaves to another check, such as `0x00`:
            // skip it without breaking the decimal run around it.
            i = next;
            continue;
        }
        let b = content[i];
        let separator = b == b','
            || b == b';'
            || b == b'\\'
            || b == b')'
            || b.is_ascii_whitespace()
            || (matches!(b, b'+' | b'-')
                && content.get(i + 1).is_some_and(u8::is_ascii_digit));
        if !separator && run > 0 {
            runs.push(run);
            run = 0;
        }
        i += 1;
    }
    if run > 0 {
        runs.push(run);
    }
    runs
}

/// Whether digits inside string literals count as numeric payload. Code
/// files' literals do; Markdown prose and line-local prose files' quotes are
/// prose, where a documentation sample of 1,030 digits stays free (2026-12-10).
fn reads_literal_digits(kind: Kind) -> bool {
    !matches!(kind, Kind::Markdown | Kind::LineLocal)
}

/// The numeric runs inside one string literal, read with the same separators
/// as [`numeric_runs`]: commas, semicolons, whitespace, backslashes, a closing
/// parenthesis and a sign keep a run together; anything else breaks it.
/// Semicolons matter because a quoted list can be `77; 90; ...`, which split
/// 4,096 values (18,738 bytes) into sub-floor runs until 2026-12-11. `\xNN`
/// and `0x` tokens are skipped without breaking, as in the main loop. A quoted
/// decimal list of 4,096 byte values is about 10,000 digits and counts here.
fn numeric_literal_runs(content: &[u8], from: usize, to: usize) -> Vec<usize> {
    let mut runs = Vec::new();
    let mut run = 0;
    let mut i = from;
    while i < to {
        if content[i] == b'('
            && let Some((digits, next)) = single_number_paren(content, i)
        {
            run += digits;
            i = next;
            continue;
        }
        if content[i] == b'\\' && matches!(content.get(i + 1), Some(b'x' | b'X')) {
            let mut j = i + 2;
            while content
                .get(j)
                .is_some_and(|b| b.is_ascii_hexdigit() || *b == b'_')
            {
                j += 1;
            }
            while content.get(j).is_some_and(u8::is_ascii_alphanumeric) {
                j += 1;
            }
            i = j.min(to);
            continue;
        }
        let (digits, next) = numeric_token(content, i);
        if digits > 0 {
            run += digits;
            i = next;
            continue;
        }
        if next > i {
            i = next;
            continue;
        }
        let b = content[i];
        let separator = b == b','
            || b == b';'
            || b == b'\\'
            || b == b')'
            || b.is_ascii_whitespace()
            || (matches!(b, b'+' | b'-')
                && content.get(i + 1).is_some_and(u8::is_ascii_digit));
        if !separator && run > 0 {
            runs.push(run);
            run = 0;
        }
        i += 1;
    }
    if run > 0 {
        runs.push(run);
    }
    runs
}

/// A parenthesised single numeric literal at `at`, `(77)`: the digits and the
/// index past `)`. Punctuation around one value does not split a run; a
/// parenthesised pair (`(58, 5)`) is a table row and does.
fn single_number_paren(content: &[u8], at: usize) -> Option<(usize, usize)> {
    if content.get(at) != Some(&b'(') {
        return None;
    }
    let mut j = at + 1;
    while content.get(j).is_some_and(u8::is_ascii_whitespace) {
        j += 1;
    }
    if j >= content.len() {
        return None;
    }
    let (digits, next) = numeric_token(content, j);
    if digits == 0 {
        return None;
    }
    let mut k = next;
    while content.get(k).is_some_and(u8::is_ascii_whitespace) {
        k += 1;
    }
    (content.get(k) == Some(&b')')).then_some((digits, k + 1))
}

/// The per-run numeric count and the whole-file total of payload-scale runs.
fn numeric_profile(kind: Kind, content: &[u8]) -> (usize, usize) {
    let runs = numeric_runs(kind, content);
    let longest = runs.iter().copied().max().unwrap_or(0);
    let total = runs
        .iter()
        .filter(|&&digits| digits >= NUMERIC_TOTAL_FLOOR)
        .sum();
    (longest, total)
}

/// Digits in a decimal, binary or octal literal starting at `i`, and the index
/// after its type suffix. `(0, i)` when `content[i]` starts none; a `0x`
/// literal, which HexRun measures, returns `(0, j)` past the whole token.
fn numeric_token(content: &[u8], i: usize) -> (usize, usize) {
    let (radix, start) = match (content[i], content.get(i + 1).copied()) {
        // `0x` literals are HexRun's to measure; counting their digits here
        // would charge every `xxd -i` array twice and trip the
        // frame_users.rs exception, which waives HexRun alone. Consume the
        // whole token, including its suffix, and count nothing.
        (b'0', Some(b'x' | b'X')) => {
            let mut j = i + 2;
            while content
                .get(j)
                .is_some_and(|b| b.is_ascii_hexdigit() || *b == b'_')
            {
                j += 1;
            }
            while content.get(j).is_some_and(u8::is_ascii_alphanumeric) {
                j += 1;
            }
            return (0, j);
        }
        (b'0', Some(b'b' | b'B')) => (2u32, i + 2),
        (b'0', Some(b'o' | b'O')) => (8, i + 2),
        (b, _) if b.is_ascii_digit() => (10, i),
        _ => return (0, i),
    };
    let mut j = start;
    let mut digits = 0;
    while let Some(&b) = content.get(j) {
        if b == b'_' {
            j += 1;
        } else if (b as char).is_digit(radix) {
            digits += 1;
            j += 1;
        } else {
            break;
        }
    }
    // Skip a type suffix such as `u8`, `u32` or `usize`.
    while content.get(j).is_some_and(u8::is_ascii_alphanumeric) {
        j += 1;
    }
    (digits, j)
}

#[cfg(test)]
mod tests {
    use super::{
        BASE64_RUN_MIN, Check, EXCEPTIONS, Kind, MAX_BASE64_BYTES, MAX_ENCODED_RUN, MAX_FILE_SIZE,
        MAX_HEX_BYTES, MAX_HEX_LITERAL_BYTES, MAX_LITERAL_GAP, MAX_NUMERIC_TOTAL,
        base64_byte_count, check, check_with, escaped_byte_count, hex_byte_count,
        longest_encoded_run, longest_hex_literal_run, quoted_short_byte_count,
    };

    /// Enforces the policy wherever tests run, even in clones without the hook.
    #[test]
    fn repository_passes_policy() {
        super::run(&crate::workspace_root(), false).unwrap();
    }


    #[test]
    fn accepts_source() {
        assert!(check("crates/x/src/lib.rs", b"fn main() {}\n").is_empty());
        assert!(check(".gitignore", b"/target/\n").is_empty());
        assert!(check(".githooks/pre-commit", b"#!/bin/sh\n").is_empty());
        assert!(check("bindings.ini", b"MoveUp = W\n").is_empty());
    }

    #[test]
    fn accepts_only_the_root_bindings_template_with_content_checks() {
        assert!(check("bindings.ini", b"MoveUp = W\n").is_empty());
        assert!(!check("other/bindings.ini", b"MoveUp = W\n").is_empty());
        assert!(!check("bindings.ini", b"MZ\x90\0").is_empty());
    }

    #[test]
    fn rejects_game_like_files() {
        assert!(!check("bindings.ini", b"MZ\x90\0").is_empty());
        assert!(!check("assets/bindings.ini", b"MoveUp = W\n").is_empty());
        assert!(!check("assets/tex.dds", b"DDS \x7c\0\0\0").is_empty());
        assert!(
            !check("notes.txt", b"MZ\x90\0").is_empty(),
            "magic wins over extension"
        );
        assert!(
            !check("data.bin", b"hello").is_empty(),
            "extension not allowed"
        );
        assert!(
            !check("a.rs", &vec![b'a'; 600 * 1024]).is_empty(),
            "a long unbroken run"
        );
    }

    #[test]
    fn rejects_data_smuggled_into_text() {
        let blob = format!("const DATA: &str = \"{}\";", "A1".repeat(400));
        assert!(!check("src/blob.rs", blob.as_bytes()).is_empty());
    }

    /// Synthetic bytes, never game data.
    fn synthetic(n: u32) -> impl Iterator<Item = u32> {
        (0..n).map(|i| (i * 37 + 11) % 256)
    }

    #[test]
    fn rejects_data_smuggled_as_an_escaped_byte_string() {
        // 4096 bytes as one unbroken `\xNN` hex run, the shape a byte-string
        // literal of copied data takes.
        let esc: String = synthetic(4096).map(|b| format!("\\x{b:02x}")).collect();
        let src = format!("pub const DATA: &[u8] = b\"{esc}\";\n");
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "{} bytes of \\x-escaped hex passed",
            src.len()
        );
    }

    #[test]
    fn rejects_data_smuggled_as_a_hex_byte_array() {
        // `xxd -i` style: 4096 bytes as hex literals.
        let lits: Vec<String> = synthetic(4096).map(|b| format!("0x{b:02x}")).collect();
        let src = format!("pub const DATA: [u8; 4096] = [{}];\n", lits.join(", "));
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "{} bytes of hex array passed",
            src.len()
        );
        // A short constant table, like the 16-entry ones in the tree, stays legal.
        let table: Vec<String> = synthetic(16).map(|w| format!("0x{w:08x}_u32")).collect();
        let src = format!(
            "const T: [u32; 16] = [\n    {},\n];\n",
            table.join(",\n    ")
        );
        assert!(check("src/table.rs", src.as_bytes()).is_empty());
    }

    #[test]
    fn size_boundary_is_under_one_mib() {
        // docs/asset-policy.md says "smaller than 1 MiB": exactly 1 MiB is refused.
        let at_limit = "a ".repeat(MAX_FILE_SIZE / 2);
        assert_eq!(at_limit.len(), MAX_FILE_SIZE);
        assert!(
            !check("src/a.rs", at_limit.as_bytes()).is_empty(),
            "a file of exactly 1 MiB passed"
        );
        let under = "a ".repeat(MAX_FILE_SIZE / 2 - 1);
        assert!(
            check("src/a.rs", under.as_bytes()).is_empty(),
            "a file just under 1 MiB was refused"
        );
    }

    #[test]
    fn a_run_of_exactly_the_limit_is_allowed() {
        // docs/asset-policy.md refuses runs "longer than 512": the boundary
        // itself is legal (crates/lvinux-shader/src/emit/container.rs holds one).
        let at_limit = format!("const S: &str = \"{}\";", "A1".repeat(MAX_ENCODED_RUN / 2));
        assert!(check("src/s.rs", at_limit.as_bytes()).is_empty());
        let over = format!(
            "const S: &str = \"{}\";",
            "A1".repeat(MAX_ENCODED_RUN / 2 + 1)
        );
        assert!(!check("src/s.rs", over.as_bytes()).is_empty());
    }

    #[test]
    fn rejects_data_smuggled_as_chunked_escaped_strings() {
        // 4096 bytes as sixteen `concat!` chunks of 256: every run stays at
        // 512 hex digits and 2 encoded characters, so the per-run checks are
        // blind to it; the whole-file escape budget is what refuses it.
        let bytes: Vec<u32> = synthetic(4096).collect();
        let chunks: Vec<String> = bytes
            .chunks(256)
            .map(|chunk| {
                let esc: String = chunk.iter().map(|b| format!("\\x{:02x}", *b)).collect();
                format!("\"{esc}\"")
            })
            .collect();
        let src = format!("const DATA: &str = concat!({});\n", chunks.join(", "));
        assert!(
            longest_hex_literal_run(src.as_bytes()) <= MAX_ENCODED_RUN,
            "the per-run hex check sees this shape"
        );
        assert!(
            longest_encoded_run(src.as_bytes()).unwrap_or(0) <= MAX_ENCODED_RUN,
            "the per-run encoded check sees this shape"
        );
        assert_eq!(escaped_byte_count(src.as_bytes()), 4096);
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "{} bytes of chunked \\x escapes passed",
            src.len()
        );
    }

    #[test]
    fn an_exception_waives_only_the_checks_it_names() {
        let checks = |path: &str, content: &[u8], waived: &[Check]| -> Vec<Check> {
            check_with(path, content, waived)
                .into_iter()
                .map(|(check, _)| check)
                .collect()
        };
        // frame_users.rs waives HexRun. An `xxd -i` array trips exactly that check and
        // the waiver silences it; the same file with chunked `\xNN` escapes still fails
        // the whole-file budget, which the exception does not name.
        let path = "crates/lvinux-loader/src/heap_sites/frame_users.rs";
        let lits: Vec<String> = synthetic(4096).map(|b| format!("0x{b:02x}")).collect();
        let array = format!("pub const DATA: [u8; 4096] = [{}];\n", lits.join(", "));
        assert_eq!(checks(path, array.as_bytes(), &[]), vec![Check::HexRun]);
        assert!(checks(path, array.as_bytes(), &[Check::HexRun]).is_empty());
        // Every group of an ASCII-range array starts with a decimal digit, so
        // a numeric counter that failed to leave `0x` tokens alone would charge
        // this one a second time and the HexRun waiver would not cover it.
        let lits: Vec<String> = (0..4096u32).map(|i| format!("0x{:02x}", i % 0xa0)).collect();
        let array = format!("pub const DATA: [u8; 4096] = [{}];\n", lits.join(", "));
        assert_eq!(checks(path, array.as_bytes(), &[]), vec![Check::HexRun]);
        assert!(checks(path, array.as_bytes(), &[Check::HexRun]).is_empty());

        let bytes: Vec<u32> = synthetic(4096).collect();
        let chunks: Vec<String> = bytes
            .chunks(256)
            .map(|chunk| {
                let esc: String = chunk.iter().map(|b| format!("\\x{:02x}", *b)).collect();
                format!("\"{esc}\"")
            })
            .collect();
        let chunked = format!("const DATA: &str = concat!({});\n", chunks.join(", "));
        let got = checks(path, chunked.as_bytes(), &[Check::HexRun]);
        assert!(
            got.contains(&Check::EscapedBytes),
            "the whole-file budget was waived too: {got:?}"
        );

        // A BCPack golden waives only the whole-file hex budget: chunked hex
        // strings it names pass, while every other check still runs.
        let golden = "crates/lvinux-formats/src/bcpack_goldens/bc6.rs";
        let hex: String = synthetic(4096).map(|b| format!("{b:02x}")).collect();
        let chunks: Vec<String> = hex
            .as_bytes()
            .chunks(MAX_ENCODED_RUN)
            .map(|chunk| format!("\"{}\"", std::str::from_utf8(chunk).unwrap()))
            .collect();
        let packed = format!("const DATA: &[&str] = &[{}];\n", chunks.join(", "));
        assert_eq!(checks(golden, packed.as_bytes(), &[]), vec![Check::HexBytes]);
        assert!(checks(golden, packed.as_bytes(), &[Check::HexBytes]).is_empty());

        // bcpack-tables.bin waives Extension and Nul; a forbidden signature or the size
        // limit still refuses it.
        let bin = "crates/lvinux-formats/src/bcpack-tables.bin";
        let waived: &[Check] = &[Check::Extension, Check::Nul];
        assert!(checks(bin, b"hello", waived).is_empty());
        let mut pe = b"MZ".to_vec();
        pe.extend_from_slice(&[0u8; 16]);
        assert_eq!(checks(bin, &pe, waived), vec![Check::Magic]);
        assert!(
            checks(bin, &vec![b'a'; MAX_FILE_SIZE], waived).contains(&Check::Size),
            "a file at the size limit passed an exception that does not waive Size"
        );
    }

    #[test]
    fn rejects_data_smuggled_as_chunked_hex_strings() {
        // 32 KiB of payload as 128 string literals of 512 hex characters: every
        // per-run check is blind (the literals sit exactly at the per-run limit),
        // so only the whole-file hex budget refuses it.
        let hex: String = synthetic(32768).map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex.len(), 65536);
        let chunks: Vec<String> = hex
            .as_bytes()
            .chunks(MAX_ENCODED_RUN)
            .map(|chunk| format!("\"{}\"", std::str::from_utf8(chunk).unwrap()))
            .collect();
        let src = format!(
            "const DATA: &[&str] = &[\n    {},\n];\n",
            chunks.join(",\n    ")
        );
        assert!(
            longest_encoded_run(src.as_bytes()).unwrap_or(0) <= MAX_ENCODED_RUN,
            "the per-run encoded check sees this shape"
        );
        assert_eq!(longest_hex_literal_run(src.as_bytes()), 0);
        assert_eq!(escaped_byte_count(src.as_bytes()), 0);
        assert_eq!(hex_byte_count("src/data.rs", src.as_bytes()), 32768);
        assert_eq!(
            base64_byte_count(src.as_bytes()),
            0,
            "pure hex is left to the hex budget"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "{} bytes of chunked hex strings passed",
            src.len()
        );

        // The same payload at exactly checksum length: 1,024 quoted literals
        // of 64 hex characters. Every per-run check stops at 512, base64
        // leaves pure hex out, and 64 characters is the length of a hash --
        // but 32,768 bytes of them are not hashes.
        let chunks: Vec<String> = hex
            .as_bytes()
            .chunks(BASE64_RUN_MIN)
            .map(|chunk| format!("\"{}\"", std::str::from_utf8(chunk).unwrap()))
            .collect();
        let checksum_sized = format!(
            "const DATA: &[&str] = &[\n    {},\n];\n",
            chunks.join(",\n    ")
        );
        assert_eq!(
            longest_encoded_run(checksum_sized.as_bytes()),
            Some(BASE64_RUN_MIN),
            "the per-run encoded check sees this shape"
        );
        assert_eq!(longest_hex_literal_run(checksum_sized.as_bytes()), 0);
        assert_eq!(escaped_byte_count(checksum_sized.as_bytes()), 0);
        assert_eq!(base64_byte_count(checksum_sized.as_bytes()), 0);
        assert_eq!(
            hex_byte_count("src/data.rs", checksum_sized.as_bytes()),
            32768
        );
        assert!(
            !check("src/data.rs", checksum_sized.as_bytes()).is_empty(),
            "{} bytes of checksum-sized hex strings passed",
            checksum_sized.len()
        );

        // Joined with `_` inside one literal, the groups are still 64-character
        // runs: underscore is not payload.
        let joined = format!(
            "const DATA: &str = \"{}\";\n",
            hex.as_bytes()
                .chunks(BASE64_RUN_MIN)
                .map(|chunk| std::str::from_utf8(chunk).unwrap())
                .collect::<Vec<_>>()
                .join("_")
        );
        assert_eq!(
            longest_encoded_run(joined.as_bytes()),
            Some(BASE64_RUN_MIN)
        );
        assert_eq!(hex_byte_count("src/data.rs", joined.as_bytes()), 32768);
        assert!(
            !check("src/data.rs", joined.as_bytes()).is_empty(),
            "{} bytes of underscore-joined hex passed",
            joined.len()
        );
    }

    #[test]
    fn hex_runs_of_checksum_length_count_except_cargo_lock_checksums() {
        // Cargo.lock's checksums are exactly 64 hex characters and there are
        // dozens of them: that file's `checksum = "..."` values are the one
        // place a 64-character run is a hash, not payload.
        let checksum = format!("checksum = \"{}\"\n", "0123456789abcdef".repeat(4));
        assert_eq!(hex_byte_count("Cargo.lock", checksum.as_bytes()), 0);
        assert!(check("Cargo.lock", checksum.as_bytes()).is_empty());

        // The same line in any other file counts: 32 bytes, under the budget.
        assert_eq!(hex_byte_count("src/h.rs", checksum.as_bytes()), 32);
        assert!(check("src/h.rs", checksum.as_bytes()).is_empty());

        // Cargo.lock's 33 checksum lines are 1,056 bytes of hashes and stay
        // zero; the same lines outside Cargo.lock trip the whole-file budget.
        let many = checksum.repeat(33);
        assert_eq!(hex_byte_count("Cargo.lock", many.as_bytes()), 0);
        assert!(check("Cargo.lock", many.as_bytes()).is_empty());
        assert_eq!(hex_byte_count("src/h.rs", many.as_bytes()), 1056);
        assert!(
            !check("src/h.rs", many.as_bytes()).is_empty(),
            "33 checksum-sized runs outside Cargo.lock passed"
        );

        // Below HEX_TEXT_RUN_FLOOR (32 characters) a run is ordinary code; at
        // the floor it counts 16 bytes; one character more counts 32.
        let short = "0123456789abcdef".repeat(2);
        let below = format!("const H: &str = \"{}\";\n", &short[..31]);
        assert_eq!(hex_byte_count("src/h.rs", below.as_bytes()), 0);
        let at_floor = format!("const H: &str = \"{short}\";\n");
        assert_eq!(hex_byte_count("src/h.rs", at_floor.as_bytes()), 16);
        assert!(check("src/h.rs", at_floor.as_bytes()).is_empty());
        let over = format!("const H: &str = \"{}0\";\n", "0123456789abcdef".repeat(4));
        assert_eq!(hex_byte_count("src/h.rs", over.as_bytes()), 32);
        assert!(
            check("src/h.rs", over.as_bytes()).is_empty(),
            "one short run is under the budget"
        );
    }

    #[test]
    fn frame_users_waives_only_the_check_it_trips() {
        // 2026-12-09: the live file's whole-file hex and base64 totals are
        // zero; only the mechanical hex-run count trips. Pinned so a future
        // regeneration cannot inherit a hex-budget waiver it does not need.
        let frame = EXCEPTIONS
            .iter()
            .find(|e| e.path.ends_with("heap_sites/frame_users.rs"))
            .expect("frame_users.rs has an exception");
        assert_eq!(frame.waived, &[Check::HexRun]);
    }

    #[test]
    fn rejects_data_smuggled_as_chunked_base64() {
        // 1536 base64 characters in 76-character literals: short of the
        // per-run limit, over the whole-file budget.
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let payload: Vec<u8> = synthetic(1536)
            .map(|b| alphabet[(b as usize) % alphabet.len()])
            .collect();
        let chunks: Vec<String> = payload
            .chunks(76)
            .map(|chunk| format!("\"{}\"", std::str::from_utf8(chunk).unwrap()))
            .collect();
        let src = format!("const DATA: &[&str] = &[{}];\n", chunks.join(", "));
        assert!(
            longest_encoded_run(src.as_bytes()).unwrap_or(0) <= MAX_ENCODED_RUN,
            "the per-run encoded check sees this shape"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "chunked base64 passed"
        );
    }

    #[test]
    fn rejects_data_smuggled_as_sub_checksum_length_quoted_literals() {
        // 30,000 bytes as base64-shaped text: 40,000 characters. Split into 635
        // string literals of 63 characters, the shape every counter used to miss
        // (2026-12-09): 63 is under BASE64_RUN_MIN, so base64_byte_count filtered
        // it out and hex_byte_count skipped it, while the per-run checks stop at
        // 512. The literals are the payload, and the quote is what says so.
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let encoded: String = synthetic(40000)
            .map(|b| alphabet[(b as usize) % alphabet.len()] as char)
            .collect();
        assert_eq!(encoded.len(), 40000, "30,000 bytes of base64 is 40,000 characters");
        let chunks: Vec<String> = encoded
            .as_bytes()
            .chunks(63)
            .map(|chunk| format!("\"{}\"", std::str::from_utf8(chunk).unwrap()))
            .collect();
        assert_eq!(chunks.len(), 635);
        let src = format!(
            "const DATA: &[&str] = &[\n    {},\n];\n",
            chunks.join(",\n    ")
        );
        assert!(
            longest_encoded_run(src.as_bytes()).unwrap_or(0) <= MAX_ENCODED_RUN,
            "the per-run encoded check sees this shape"
        );
        assert_eq!(longest_hex_literal_run(src.as_bytes()), 0);
        assert_eq!(escaped_byte_count(src.as_bytes()), 0);
        assert_eq!(
            base64_byte_count(src.as_bytes()),
            0,
            "the old whole-file counter filtered 63-character runs out"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "{} bytes of 63-character base64 literals passed",
            src.len()
        );

        // The same text at every chunk size down to one character: no split slips.
        for size in [1usize, 2, 3, 4, 8, 15, 31, 63] {
            let chunks: Vec<String> = encoded
                .as_bytes()
                .chunks(size)
                .map(|chunk| format!("\"{}\"", std::str::from_utf8(chunk).unwrap()))
                .collect();
            let src = format!(
                "const DATA: &[&str] = &[\n    {},\n];\n",
                chunks.join(",\n    ")
            );
            assert!(
                !check("src/data.rs", src.as_bytes()).is_empty(),
                "{size}-character base64 literals passed"
            );
        }
    }

    #[test]
    fn short_quoted_hex_literals_count_too() {
        // 2,048 hex bytes (4,096 characters) in 31-character literals: under
        // HEX_TEXT_RUN_FLOOR, so the whole-file counter leaves them to the
        // short-literal path.
        let hex: String = synthetic(2048).map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex.len(), 4096);
        let chunks: Vec<String> = hex
            .as_bytes()
            .chunks(31)
            .map(|chunk| format!("\"{}\"", std::str::from_utf8(chunk).unwrap()))
            .collect();
        let src = format!(
            "const DATA: &[&str] = &[\n    {},\n];\n",
            chunks.join(",\n    ")
        );
        assert_eq!(
            hex_byte_count("src/data.rs", src.as_bytes()),
            0,
            "31-character runs are below the whole-file floor"
        );
        assert!(
            quoted_short_byte_count(src.as_bytes()).0 > MAX_HEX_BYTES,
            "the short-literal path missed 31-character hex chunks"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "{:?} bytes of 31-character hex literals passed",
            src.len()
        );

        // At 32 characters the same chunks are whole-file payload runs and
        // count once, there.
        let chunks: Vec<String> = hex
            .as_bytes()
            .chunks(32)
            .map(|chunk| format!("\"{}\"", std::str::from_utf8(chunk).unwrap()))
            .collect();
        let src = format!(
            "const DATA: &[&str] = &[\n    {},\n];\n",
            chunks.join(",\n    ")
        );
        assert_eq!(hex_byte_count("src/data.rs", src.as_bytes()), 2048);
        assert!(!check("src/data.rs", src.as_bytes()).is_empty());
    }

    #[test]
    fn quoted_names_without_digits_are_not_payload() {
        // The launcher's own quoted names (D3D12 method names, card names, HLE
        // exports) are letters without digits: an isolated one is not a chunk of
        // anything, so the short-literal count leaves it out.
        let names = [
            "CreatePlacedRawUnorderedAccessViewX",
            "DeserializeGraphicsPipelineStateX",
            "SetGraphicsRootUnorderedAccessView",
            "GetFileAttributesExW",
            "Blackwell",
            "Quadro",
        ];
        for name in names {
            let src = format!("const N: &str = \"{name}\";\n");
            assert_eq!(quoted_short_byte_count(src.as_bytes()), (0, 0), "{name}");
            assert!(check("src/names.rs", src.as_bytes()).is_empty(), "{name}");
        }
        // Prose: the spaces split the literal into runs, so no run is its whole
        // content and nothing is charged.
        let prose = "const NOTE: &str = \"The launcher reads its configuration from the repository.\";\n";
        assert_eq!(quoted_short_byte_count(prose.as_bytes()), (0, 0));

        // A list of names has the same shape as a split payload, so it counts a
        // little; a handful of names stays far under the budget.
        let src = format!(
            "const NAMES: &[&str] = &[{}];\n",
            names
                .iter()
                .map(|n| format!("\"{n}\""))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let (hex, base64) = quoted_short_byte_count(src.as_bytes());
        assert_eq!(hex, 0);
        assert!(
            base64 > 0 && base64 <= MAX_BASE64_BYTES,
            "a names list counted {base64} bytes"
        );
        assert!(check("src/names.rs", src.as_bytes()).is_empty());

        // A quoted run that carries a digit is counted (a chunk can, and a name
        // like "D3D12CreateDevice" does); a few of them stay under the budget.
        let src = "const N: &str = \"D3D12CreateDevice\";\n";
        assert_eq!(quoted_short_byte_count(src.as_bytes()), (0, 12));
        assert!(check("src/n.rs", src.as_bytes()).is_empty());
    }

    #[test]
    fn rejects_data_smuggled_as_an_xxd_style_hex_dump() {
        // 2,048 bytes as `xxd` prints them inside one string literal: two hex
        // digits per byte, separated by spaces. Every payload run is two
        // characters, so the per-run and checksum-length checks are blind, and
        // the literal is not one whole run either.
        let dump = synthetic(2048)
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        let src = format!("const DUMP: &str = \"{dump}\";\n");
        assert!(longest_encoded_run(src.as_bytes()).unwrap_or(0) <= MAX_ENCODED_RUN);
        assert_eq!(longest_hex_literal_run(src.as_bytes()), 0);
        assert_eq!(escaped_byte_count(src.as_bytes()), 0);
        assert_eq!(
            hex_byte_count("src/data.rs", src.as_bytes()),
            0,
            "the whole-file run counter starts at 64 characters"
        );
        assert_eq!(quoted_short_byte_count(src.as_bytes()), (2048, 0));
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "{} bytes of xxd-style dump passed",
            src.len()
        );
    }

    #[test]
    fn rejects_data_smuggled_as_letter_only_chunked_literals() {
        // 4,096 characters of base64-alphabet letters with no digits: the digit
        // rule saw a quoted name, one literal at a time. A payload split into
        // literals is a list of them, and adjacency is the shape that gives it
        // away. Every chunk size from one character up must count.
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        let encoded: String = synthetic(4096)
            .map(|b| alphabet[(b as usize) % alphabet.len()] as char)
            .collect();
        assert_eq!(encoded.len(), 4096);
        for size in [1usize, 2, 3, 8, 31, 63] {
            let chunks: Vec<String> = encoded
                .as_bytes()
                .chunks(size)
                .map(|chunk| format!("\"{}\"", std::str::from_utf8(chunk).unwrap()))
                .collect();
            let src = format!(
                "const DATA: &[&str] = &[\n    {},\n];\n",
                chunks.join(",\n    ")
            );
            assert!(longest_encoded_run(src.as_bytes()).unwrap_or(0) <= MAX_ENCODED_RUN);
            assert_eq!(longest_hex_literal_run(src.as_bytes()), 0);
            let (_, base64) = quoted_short_byte_count(src.as_bytes());
            assert!(
                base64 > MAX_BASE64_BYTES,
                "{size}-character letter literals counted {base64} bytes"
            );
            assert!(
                !check("src/data.rs", src.as_bytes()).is_empty(),
                "{size}-character letter-only literals passed"
            );
        }
    }

    #[test]
    fn the_checksum_exemption_is_scoped_to_the_repository_lockfiles() {
        let checksum = format!("checksum = \"{}\"\n", "0123456789abcdef".repeat(4));
        // The repository's own lockfiles: the root one and the fixture crate's.
        for path in ["Cargo.lock", "tests/fixtures/hle-probe/Cargo.lock"] {
            assert_eq!(hex_byte_count(path, checksum.as_bytes()), 0, "{path}");
            assert!(check(path, checksum.as_bytes()).is_empty(), "{path}");
        }
        // Any other file called Cargo.lock, however deep, is not one of ours:
        // its checksum-shaped 64-character run counts (32 bytes).
        for path in ["vendor/dep/Cargo.lock", "sub/Cargo.lock", "tests/fixtures/other/Cargo.lock"] {
            assert_eq!(hex_byte_count(path, checksum.as_bytes()), 32, "{path}");
        }
    }

    #[test]
    fn rejects_data_smuggled_as_one_multiline_literal() {
        // 4,096 bytes of hex (8,192 characters) inside ONE string literal, 63
        // characters per line: each line is a whole payload run, but the byte
        // before and after it is a newline, not a quote, so the old
        // whole-content rule counted nothing (2026-12-10).
        let hex: String = synthetic(4096).map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex.len(), 8192);
        let lines: Vec<&str> = hex
            .as_bytes()
            .chunks(63)
            .map(|chunk| std::str::from_utf8(chunk).unwrap())
            .collect();
        let src = format!("const DATA: &str = \"{}\";\n", lines.join("\n"));
        assert!(longest_encoded_run(src.as_bytes()).unwrap_or(0) <= MAX_ENCODED_RUN);
        assert_eq!(longest_hex_literal_run(src.as_bytes()), 0);
        assert_eq!(
            hex_byte_count("src/data.rs", src.as_bytes()),
            4030,
            "130 63-character lines are whole-file payload runs now"
        );
        let (short_hex, _) = quoted_short_byte_count(src.as_bytes());
        assert_eq!(
            short_hex, 1,
            "only the two-character tail is the short-literal path's; the 63-character lines are whole-file runs"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "one multi-line hex literal passed"
        );

        // The same shape in base64: 4,096 characters at 60 per line.
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let encoded: String = synthetic(4096)
            .map(|b| alphabet[(b as usize) % alphabet.len()] as char)
            .collect();
        assert_eq!(encoded.len(), 4096);
        let lines: Vec<&str> = encoded
            .as_bytes()
            .chunks(60)
            .map(|chunk| std::str::from_utf8(chunk).unwrap())
            .collect();
        let src = format!("const DATA: &str = \"{}\";\n", lines.join("\n"));
        let (_, short_base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            short_base64 > MAX_BASE64_BYTES,
            "one multi-line base64 literal counted {short_base64} bytes"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "one multi-line base64 literal passed"
        );

        // The same split as escaped newlines on one physical line.
        let src = format!("const DATA: &str = \"{}\";\n", lines.join("\\n"));
        assert!(longest_encoded_run(src.as_bytes()).unwrap_or(0) <= MAX_ENCODED_RUN);
        let (_, short_base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            short_base64 > MAX_BASE64_BYTES,
            "one line of \\n escapes counted {short_base64} bytes"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "one line of \\n-escaped chunks passed"
        );
    }

    #[test]
    fn rejects_xxd_dumps_at_every_group_width() {
        // `xxd`'s default is -g2: FOUR hex digits per group
        // ("4865 6c6c 6f20 ..."). The rule that accepted only two-digit
        // groups charged zero for a whole default dump (2026-12-10).
        let hex: String = synthetic(4096).map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex.len(), 8192);
        for digits in [2usize, 4, 8, 16, 32] {
            let groups: Vec<&str> = hex
                .as_bytes()
                .chunks(digits)
                .map(|chunk| std::str::from_utf8(chunk).unwrap())
                .collect();
            let src = format!("const DUMP: &str = \"{}\";\n", groups.join(" "));
            assert!(longest_encoded_run(src.as_bytes()).unwrap_or(0) <= MAX_ENCODED_RUN);
            let whole = hex_byte_count("src/data.rs", src.as_bytes());
            let short = quoted_short_byte_count(src.as_bytes()).0;
            assert_eq!(
                short + whole,
                4096,
                "{digits}-digit groups counted the wrong number of bytes"
            );
            assert!(
                !check("src/data.rs", src.as_bytes()).is_empty(),
                "{digits}-digit xxd groups passed"
            );
        }
    }

    #[test]
    fn rejects_code_separated_letter_only_literals() {
        // 4,096 letters of the base64 alphabet, no digits, split into
        // 32-character chunks written as `"chunk".to_string()`. The old
        // adjacency rule broke on the alphanumerics of the call, so nothing
        // was charged (2026-12-10).
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        let encoded: String = synthetic(4096)
            .map(|b| alphabet[(b as usize) % alphabet.len()] as char)
            .collect();
        assert_eq!(encoded.len(), 4096);

        let chunks: Vec<String> = encoded
            .as_bytes()
            .chunks(32)
            .map(|chunk| format!("\"{}\".to_string()", std::str::from_utf8(chunk).unwrap()))
            .collect();
        let src = format!("fn f() {{\n    let _ = vec![{}];\n}}\n", chunks.join(", "));
        let (_, base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "a `.to_string()` list counted {base64} bytes"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "a `.to_string()` list passed"
        );

        // A comment between the chunks.
        let chunks: Vec<String> = encoded
            .as_bytes()
            .chunks(32)
            .map(|chunk| format!("\"{}\", // part", std::str::from_utf8(chunk).unwrap()))
            .collect();
        let src = format!(
            "const DATA: &[&str] = &[\n    {},\n];\n",
            chunks.join("\n    ")
        );
        let (_, base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "a commented list counted {base64} bytes"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "a commented list passed"
        );

        // Separate `const` declarations.
        let consts: Vec<String> = encoded
            .as_bytes()
            .chunks(32)
            .enumerate()
            .map(|(n, chunk)| {
                format!(
                    "const C{n}: &str = \"{}\";",
                    std::str::from_utf8(chunk).unwrap()
                )
            })
            .collect();
        let src = format!("{}\n", consts.join("\n"));
        let (_, base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "separate consts counted {base64} bytes"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "separate consts passed"
        );
    }

    #[test]
    fn letter_literals_group_only_across_the_measured_gap() {
        // The split points a payload uses are short: `MAX_LITERAL_GAP` = 32
        // covers the measured 16-24-byte call/comment/const shapes. Names
        // spread through a file must stay free, or unrelated names would be
        // charged (the unbounded rule put host.rs at 2,106 base64 bytes).
        let near = "const N: &[&str] = &[\"Alpha\".to_string(), \"Bravo\".to_string()];\n";
        assert!(
            quoted_short_byte_count(near.as_bytes()).1 > 0,
            "two names a call apart were not charged"
        );
        // Whitespace and comments are padding, not gap: they cannot hide a
        // payload (a payload split by them is still one group), so only real
        // code between the literals bounds the group.
        let far = format!(
            "const A: &str = \"Alpha\";const {}:u8=0;const B:&str=\"Bravo\";\n",
            "x".repeat(MAX_LITERAL_GAP + 1)
        );
        assert_eq!(
            quoted_short_byte_count(far.as_bytes()),
            (0, 0),
            "two names beyond the measured gap were charged"
        );
    }

    /// The reviewer's 30,000-byte shape: 40,000 base64 characters as 635
    /// 63-character literals. Returns the source.
    fn chunked_base64_body() -> String {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let encoded: String = synthetic(40_000)
            .map(|b| alphabet[(b as usize) % alphabet.len()] as char)
            .collect();
        let chunks: Vec<String> = encoded
            .as_bytes()
            .chunks(63)
            .map(|chunk| format!("\"{}\"", std::str::from_utf8(chunk).unwrap()))
            .collect();
        format!(
            "const DATA: &[&str] = &[\n    {},\n];\n",
            chunks.join(",\n    ")
        )
    }

    // FINDING 1. A stray quote outside a literal used to flip the file-order
    // pairing: every later literal became a gap and nothing was scanned.
    #[test]
    fn finding_1_a_stray_quote_does_not_flip_literal_pairing() {
        let body = chunked_base64_body();
        assert!(
            !check("src/data.rs", body.as_bytes()).is_empty(),
            "the baseline payload was not charged"
        );
        let prefixes = [
            ("line comment", "// a lone \" in a comment is ordinary\n"),
            ("block comment", "/* a lone \" in a block comment */\n"),
            ("char literal", "let q = '\"'; // the quote is the char\n"),
            (
                "escaped char literals",
                "let q = '\\''; let r = '\\\\';\n",
            ),
            (
                "raw string",
                "let s = r#\"ends with a backslash \\\"#;\n",
            ),
        ];
        for (what, prefix) in prefixes {
            let src = format!("{prefix}{body}");
            let (_, base64) = quoted_short_byte_count(src.as_bytes());
            assert!(
                base64 > MAX_BASE64_BYTES,
                "a {what} prefix made the 30,000-byte payload free ({base64} bytes)"
            );
            assert!(
                !check("src/data.rs", src.as_bytes()).is_empty(),
                "a {what} prefix made the 30,000-byte payload pass"
            );
        }
    }

    // FINDING 2. Payload separated by ordinary separators inside a literal,
    // xxd's own offset column and ASCII gutter, and base64url runs.
    #[test]
    fn finding_2_separator_payload_inside_a_literal_counts() {
        // Two 62-hex runs on one line: too long for the old group cap and not
        // one run. 17 lines are 1,054 bytes.
        let a = "a1".repeat(31);
        let b = "b2".repeat(31);
        let line = format!("\"{a} {b}\"");
        let src = format!("const DATA: &[&str] = &[{},];\n", vec![line; 17].join(", "));
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "two 62-hex runs on one line passed"
        );

        // 32-digit groups with one 34-digit group present: the old rule
        // rejected the whole literal on the long group. One 34-digit group
        // covers the first 17 bytes; 32-digit groups cover the rest.
        let hex: String = synthetic(2048).map(|b| format!("{b:02x}")).collect();
        let (long, rest) = hex.split_at(34);
        let mut all: Vec<&str> = vec![long];
        all.extend(
            rest.as_bytes()
                .chunks(32)
                .map(|c| std::str::from_utf8(c).unwrap()),
        );
        let rebuilt = all.join(" ");
        let src = format!("const DUMP: &str = \"{rebuilt}\";\n");
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "a 34-digit group among 32-digit groups passed"
        );

        // Real `xxd` output: an offset column and an ASCII gutter on every
        // line, 128 lines of 16 bytes.
        let bytes: Vec<u8> = synthetic(2048).map(|b| b as u8).collect();
        let mut dump = String::new();
        for (n, chunk) in bytes.chunks(16).enumerate() {
            dump.push_str(&format!("{:08x}: ", n * 16));
            dump.push_str(
                &chunk
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            );
            dump.push_str("  ");
            // The gutter of a real dump shows printable bytes literally; a
            // quote or backslash would end this test's own Rust string, so
            // those two are shown as `.` like the non-printables.
            dump.push_str(
                &chunk
                    .iter()
                    .map(|&b| {
                        if (0x20..0x7f).contains(&b) && b != b'"' && b != b'\\' {
                            b as char
                        } else {
                            '.'
                        }
                    })
                    .collect::<String>(),
            );
            dump.push('\n');
        }
        let src = format!("const DUMP: &str = \"{dump}\";\n");
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "real xxd output with its offset column and gutter passed"
        );

        // base64url: 80 chunks of 60 characters, each with a `-`, both cases
        // and a digit. `is_payload` split every chunk into short pieces.
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut encoded: Vec<u8> = synthetic(80 * 60)
            .map(|b| alphabet[(b as usize) % alphabet.len()])
            .collect();
        for chunk in encoded.chunks_mut(60) {
            chunk[0] = b'A';
            chunk[1] = b'a';
            chunk[2] = b'0';
            chunk[30] = b'-';
        }
        let encoded = String::from_utf8(encoded).unwrap();
        let chunks: Vec<String> = encoded
            .as_bytes()
            .chunks(60)
            .map(|chunk| format!("\"{}\"", std::str::from_utf8(chunk).unwrap()))
            .collect();
        let src = format!(
            "const DATA: &[&str] = &[\n    {},\n];\n",
            chunks.join(",\n    ")
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "60-character base64url chunks passed"
        );
    }

    // FINDING 3. `\u{...}`, `\uNNNN` and octal `\NNN` escapes were invisible.
    #[test]
    fn finding_3_escapes_beyond_x_are_decoded() {
        let shapes: [(&str, fn(u32) -> String); 3] = [
            ("\\u{..}", |b| format!("\\u{{{b:02x}}}")),
            ("\\uNNNN", |b| format!("\\u{b:04x}")),
            ("octal", |b| format!("\\{b:03o}")),
        ];
        for (what, encode) in shapes {
            let esc: String = synthetic(4096).map(encode).collect();
            let src = format!("const DATA: &str = \"{esc}\";\n");
            assert!(
                !check("src/data.rs", src.as_bytes()).is_empty(),
                "4,096 bytes as {what} escapes passed"
            );
        }
    }

    // FINDING 4. A pad comment between letter literals hid the split: the
    // group's gap included the comment's own text.
    #[test]
    fn finding_4_padding_does_not_split_letter_literal_groups() {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        let encoded: String = synthetic(4096)
            .map(|b| alphabet[(b as usize) % alphabet.len()] as char)
            .collect();
        let chunks: Vec<&str> = encoded
            .as_bytes()
            .chunks(32)
            .map(|chunk| std::str::from_utf8(chunk).unwrap())
            .collect();

        // 32-character consts each followed by a long pad comment.
        let consts: Vec<String> = chunks
            .iter()
            .enumerate()
            .map(|(n, chunk)| {
                format!(
                    "const C{n}: &str = \"{chunk}\"; // {}\n",
                    "pad ".repeat(40)
                )
            })
            .collect();
        let src = consts.concat();
        let (_, base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "pad comments split the group ({base64} bytes)"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "a pad-comment-separated split passed"
        );

        // The same bytes separated by runs of whitespace instead.
        let consts: Vec<String> = chunks
            .iter()
            .enumerate()
            .map(|(n, chunk)| {
                format!(
                    "const W{n}: &str = \"{chunk}\";{}",
                    " ".repeat(200)
                )
            })
            .collect();
        let src = consts.concat();
        let (_, base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "whitespace padding split the group ({base64} bytes)"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "a whitespace-separated split passed"
        );
    }

    // FINDING 5. Decimal and binary initializer arrays were invisible.
    #[test]
    fn finding_5_decimal_and_binary_arrays_count() {
        let lits: Vec<String> = synthetic(4096).map(|b| b.to_string()).collect();
        let src = format!("pub const DATA: [u8; 4096] = [{}];\n", lits.join(", "));
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "a 4,096-byte decimal array passed"
        );

        let lits: Vec<String> = synthetic(1024).map(|b| format!("0b{b:08b}")).collect();
        let src = format!("pub const DATA: [u8; 1024] = [{}];\n", lits.join(", "));
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "a 1,024-byte binary array passed"
        );

        // A short decimal table stays legal.
        let table: Vec<String> = (0..16u32).map(|i| (i * 17 + 3).to_string()).collect();
        let src = format!("const T: [u8; 16] = [{}];\n", table.join(", "));
        assert!(
            check("src/table.rs", src.as_bytes()).is_empty(),
            "a 16-entry decimal table was refused"
        );
    }

    // FINDING 6. The documented promises: a Markdown file's prose quote must
    // not shift a fenced literal, and a quote that never closes is ignored.
    #[test]
    fn finding_6_documented_literal_reading_holds() {
        // 2,048 bytes of hex inside one fenced Rust literal, one line per 63
        // characters. A lone quote in the prose above must not flip it.
        let hex: String = synthetic(2048).map(|b| format!("{b:02x}")).collect();
        let lines: Vec<&str> = hex
            .as_bytes()
            .chunks(63)
            .map(|chunk| std::str::from_utf8(chunk).unwrap())
            .collect();
        let fenced = format!(
            "# notes\n\nA lone \" quote in prose is ordinary.\n\n```rust\nconst DATA: &str = \"{}\";\n```\n",
            lines.join("\n")
        );
        assert!(
            !check("docs/notes.md", fenced.as_bytes()).is_empty(),
            "a prose quote made the fenced 2,048-byte payload pass"
        );
        // The same fence without the prose quote: charged either way.
        let clean = format!(
            "# notes\n\n```rust\nconst DATA: &str = \"{}\";\n```\n",
            lines.join("\n")
        );
        assert!(
            !check("docs/notes.md", clean.as_bytes()).is_empty(),
            "the fenced 2,048-byte payload passed"
        );

        // A quote that never closes is not a literal and shifts nothing: the
        // good literal before it is still counted, and the trailing quote
        // itself adds no bytes.
        let quoted = format!("const DATA: &str = \"{}\";\n// trailing \"\n", lines.join("\n"));
        assert!(
            !check("src/data.rs", quoted.as_bytes()).is_empty(),
            "an unmatched trailing quote hid the literal before it"
        );
    }

    // FINDING 7. A quoted decimal list and hex-word prose are not xdd dumps.
    // Their digits still count as numeric payload: a 10,000-digit quoted byte
    // list is data (2026-12-11, finding 9), so the decimal-list shape is read
    // by the numeric counter, not charged as hex.
    #[test]
    fn finding_7_decimal_lists_and_hex_words_are_not_dumps() {
        let ids: Vec<String> = (0..1030u32).map(|i| (40 + i % 10).to_string()).collect();
        let src = format!("const IDS: &str = \"{}\";\n", ids.join(", "));
        assert_eq!(
            quoted_short_byte_count(src.as_bytes()).0,
            0,
            "a quoted decimal list was charged as hex"
        );
        assert_eq!(
            super::numeric_profile(Kind::Rust, src.as_bytes()).0,
            2060,
            "the quoted decimal list's digits were not counted"
        );
        assert!(
            !check("src/ids.rs", src.as_bytes()).is_empty(),
            "a 1,030-group quoted decimal list passed"
        );

        let src = "const WORDS: &str = \"dead beef\";\n";
        assert_eq!(
            quoted_short_byte_count(src.as_bytes()).0,
            0,
            "hex-word prose was charged as a dump"
        );
        assert!(check("src/words.rs", src.as_bytes()).is_empty());
    }

    // FINDING 1 (2026-12-10 round). The per-run counters are blind to a
    // payload split across runs whose lengths each stay legal: four 300-byte
    // decimal arrays charge 773 digits each, none over the 1,024-digit limit.
    // A whole-file budget over the same literals is what gives it away.
    #[test]
    fn whole_file_numeric_budget_refuses_split_arrays() {
        let one: Vec<String> = synthetic(300).map(|b| (b % 256).to_string()).collect();
        let array = |name: &str| format!("pub const {name}: [u8; 300] = [{}];\n", one.join(", "));
        let single = array("A");
        assert!(
            check("src/a.rs", single.as_bytes()).is_empty(),
            "one 300-byte decimal array was refused"
        );
        let four = format!("{}{}{}{}", array("A"), array("B"), array("C"), array("D"));
        assert!(
            super::numeric_profile(Kind::Rust, four.as_bytes()).1 > MAX_NUMERIC_TOTAL,
            "the four arrays' total stayed under the whole-file budget"
        );
        assert!(
            !check("src/a.rs", four.as_bytes()).is_empty(),
            "four 300-byte decimal arrays passed"
        );
    }

    // FINDING 1. Sixteen 512-digit `0x` arrays: each run sits exactly at the
    // per-run limit ("longer than 512" is refused), so only the whole-file
    // total sees the 4,096 bytes.
    #[test]
    fn whole_file_hex_budget_refuses_split_arrays() {
        let one: Vec<String> = synthetic(256).map(|b| format!("0x{b:02x}")).collect();
        let array = |name: &str| format!("pub const {name}: [u8; 256] = [{}];\n", one.join(", "));
        let single = array("H0");
        assert!(
            check("src/h.rs", single.as_bytes()).is_empty(),
            "one 256-byte 0x array was refused"
        );
        let sixteen: String = (0..16).map(|n| array(&format!("H{n}"))).collect();
        assert!(
            super::hex_literal_profile(Kind::Rust, sixteen.as_bytes()).1 > MAX_HEX_LITERAL_BYTES,
            "the sixteen arrays' total stayed under the whole-file budget"
        );
        assert!(
            !check("src/h.rs", sixteen.as_bytes()).is_empty(),
            "sixteen 256-byte 0x arrays passed"
        );
    }

    // FINDING 1's repro shapes. A parenthesised single literal and a block
    // comment between two literals are punctuation, not a run break; a line
    // comment is a line break, because what follows it is a new line of source.
    #[test]
    fn a_comment_or_parenthesis_between_literals_is_padding() {
        assert_eq!(
            super::numeric_profile(Kind::Rust, b"const D: [u8; 2] = [(77), (90)];\n").0,
            4,
            "a parenthesised decimal pair split the run"
        );
        assert_eq!(
            super::numeric_profile(Kind::Rust, b"const D: [u8; 2] = [77, /*pad*/ 90];\n").0,
            4,
            "a block comment split the decimal run"
        );
        assert_eq!(
            super::hex_literal_profile(Kind::Rust, b"const H: [u8; 2] = [0x4d, /*pad*/ 0x5a];\n").0,
            4,
            "a block comment split the hex run"
        );
        assert_eq!(
            super::hex_literal_profile(Kind::Rust, b"const H: [u8; 2] = [0x4d, // pad\n0x5a];\n").0,
            2,
            "a line comment did not end the hex run"
        );
    }

    // FINDING 2 (2026-12-10 round). 62-character base64 groups separated by
    // spaces inside one literal, ending in a short remainder without a digit:
    // every group was under the 64-character floor and the old all-groups rule
    // rejected the line. Semicolon-separated hex groups are the same shape.
    #[test]
    fn separated_base64_and_semicolon_hex_groups_count() {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut groups: Vec<String> = (0..44)
            .map(|n| {
                let mut group: Vec<u8> = synthetic(62)
                    .map(|b| alphabet[(b as usize + n) % alphabet.len()])
                    .collect();
                // Every 62-character group must hold a digit and a letter; the
                // remainder below deliberately holds neither.
                group[0] = b'A';
                group[1] = b'a';
                group[2] = b'0';
                String::from_utf8(group).unwrap()
            })
            .collect();
        groups.push("weY=".to_owned());
        let src = format!("const DATA: &str = \"{}\";\n", groups.join(" "));
        let (_, base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "44 62-character groups and a remainder counted {base64} bytes"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "space-separated 62-character base64 groups passed"
        );

        let hex: String = synthetic(2048).map(|b| format!("{b:02x}")).collect();
        let groups: Vec<&str> = hex
            .as_bytes()
            .chunks(62)
            .map(|chunk| std::str::from_utf8(chunk).unwrap())
            .collect();
        let src = format!("const DATA: &str = \"{}\";\n", groups.join(";"));
        let (short, _) = quoted_short_byte_count(src.as_bytes());
        let whole = hex_byte_count("src/data.rs", src.as_bytes());
        assert!(
            short + whole > MAX_HEX_BYTES,
            "semicolon-separated hex groups counted {} bytes",
            short + whole
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "semicolon-separated hex groups passed"
        );
    }

    // FINDING 3 (2026-12-10 round). A C++ raw string with an interior quote
    // and a PowerShell here-string are single literals: a quote inside them
    // must not shift the pairing of the payload chunks that follow.
    #[test]
    fn cpp_raw_strings_and_powershell_here_strings_keep_later_literals() {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let encoded: String = synthetic(2016)
            .map(|b| alphabet[b as usize % alphabet.len()] as char)
            .collect();
        let chunks: Vec<String> = encoded
            .as_bytes()
            .chunks(63)
            .map(|chunk| format!("\"{}\"", std::str::from_utf8(chunk).unwrap()))
            .collect();

        // The parser sees the raw string as ONE literal whose content is
        // `a " b`; a scanner that takes the interior quote for a delimiter
        // yields a shorter span instead.
        let raw = b"const char* r = R\"(a \" b)\";\n";
        let scan = super::scan(Kind::CLike, raw);
        let interior = scan
            .literals
            .iter()
            .find(|&&(start, end)| raw[start..end] == b"a \" b"[..]);
        assert!(
            interior.is_some(),
            "a C++ raw string was not scanned as one literal: {:?}",
            scan.literals
                .iter()
                .map(|&(start, end)| String::from_utf8_lossy(&raw[start..end]))
                .collect::<Vec<_>>()
        );

        let src = format!(
            "// a raw string with an interior quote\nconst char* r = R\"(a \" b)\";\n\
             const char* D[] = {{{}}};\n",
            chunks.join(", ")
        );
        assert!(
            !check("src/data.cpp", src.as_bytes()).is_empty(),
            "a C++ raw string hid the chunks after it"
        );

        // The here-string is one literal, quotes inside included.
        let here = b"$r = @\"\ninterior \" quote\n\"@\n";
        let scan = super::scan(Kind::PowerShell, here);
        let interior = scan
            .literals
            .iter()
            .find(|&&(start, end)| here[start..end] == b"\ninterior \" quote\n"[..]);
        assert!(
            interior.is_some(),
            "a PowerShell here-string was not scanned as one literal: {:?}",
            scan.literals
                .iter()
                .map(|&(start, end)| String::from_utf8_lossy(&here[start..end]))
                .collect::<Vec<_>>()
        );

        let src = format!(
            "$r = @\"\ninterior \" quote\n\"@\n$D = @({})\n",
            chunks.join(", ")
        );
        assert!(
            !check("scripts/data.ps1", src.as_bytes()).is_empty(),
            "a PowerShell here-string hid the chunks after it"
        );
    }

    // FINDING 4 (2026-12-10 round). A long unused identifier between two
    // payload-scale letter chunks is padding, not the 32 bytes of code the gap
    // rule counts, so the chunks are one group.
    #[test]
    fn identifier_padding_between_payload_scale_chunks_counts() {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        let encoded: String = synthetic(4096)
            .map(|b| alphabet[b as usize % alphabet.len()] as char)
            .collect();
        let mut src = String::new();
        for (n, chunk) in encoded.as_bytes().chunks(32).enumerate() {
            src.push_str(&format!(
                "const C{n}: &str = \"{}\";\n",
                std::str::from_utf8(chunk).unwrap()
            ));
            src.push_str(&format!(
                "const PAD_{n}_UNUSED_IDENTIFIER_LONGER_THAN_THIRTY_TWO: u8 = 0;\n"
            ));
        }
        let (_, base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "identifier padding split the group ({base64} bytes)"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "an identifier-padded split passed"
        );
    }

    // FINDING 5 (2026-12-10 round). Payload with no literal to hide in: an
    // xxd dump saved as bare text, and 63-character quoted chunks in Markdown
    // prose outside a fence.
    #[test]
    fn bare_dumps_and_markdown_prose_payloads_count() {
        let bytes: Vec<u8> = synthetic(2048).map(|b| b as u8).collect();
        let mut dump = String::new();
        for (n, chunk) in bytes.chunks(16).enumerate() {
            dump.push_str(&format!("{:08x}: ", n * 16));
            dump.push_str(
                &chunk
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            );
            dump.push('\n');
        }
        assert!(
            !check("notes.txt", dump.as_bytes()).is_empty(),
            "a 2 KB bare xxd dump passed"
        );

        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let encoded: String = synthetic(2048)
            .map(|b| alphabet[b as usize % alphabet.len()] as char)
            .collect();
        let chunks: Vec<String> = encoded
            .as_bytes()
            .chunks(63)
            .map(|chunk| format!("\"{}\"", std::str::from_utf8(chunk).unwrap()))
            .collect();
        let src = format!(
            "# Notes\n\nThe table below lists values: {}.\n",
            chunks.join(", ")
        );
        assert!(
            !check("docs/notes.md", src.as_bytes()).is_empty(),
            "63-character quoted chunks in Markdown prose passed"
        );
    }

    // FINDING 6 (2026-12-10 round). A quote with no partner on its line shifts
    // the syntax reader's pairing, so every later chunk became a gap. The
    // line-local fallback reads each line's own pair and recovers them.
    #[test]
    fn stray_quote_falls_back_to_line_local_literals() {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let encoded: String = synthetic(4032)
            .map(|b| alphabet[b as usize % alphabet.len()] as char)
            .collect();
        let chunks: Vec<String> = encoded
            .as_bytes()
            .chunks(63)
            .map(|chunk| format!("\"{}\",", std::str::from_utf8(chunk).unwrap()))
            .collect();
        let src = format!(
            "const Q: &str = \" this quote has no logical partner\n\
             const D: &[&str] = &[\n{}\n];\n",
            chunks.join("\n")
        );
        let (_, base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "a stray quote hid the chunks after it ({base64} bytes)"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "a stray quote made the chunked payload pass"
        );
    }

    // FINDING 7 (2026-12-10 round). Digits in Markdown prose are prose, not an
    // initializer array; the same digits as a code literal are caught.
    #[test]
    fn prose_numeric_digits_are_not_counted() {
        let prose = format!(
            "# Notes\n\nThe placeholder list is {}.\n",
            vec!["1"; 1030].join(", ")
        );
        assert_eq!(
            super::numeric_profile(Kind::Markdown, prose.as_bytes()).0,
            0,
            "1,030 prose digits were counted as a numeric run"
        );
        assert!(
            check("docs/notes.md", prose.as_bytes()).is_empty(),
            "a 1,030-digit prose list was refused"
        );

        let digits: String = (0..4096)
            .map(|i| char::from(b'0' + (i % 10) as u8))
            .collect();
        let src = format!("const BIG: u128 = {digits};\n");
        assert_eq!(
            super::numeric_profile(Kind::Rust, src.as_bytes()).0,
            4096,
            "a 4,096-digit code literal was not counted"
        );
        assert!(
            !check("src/n.rs", src.as_bytes()).is_empty(),
            "a 4,096-digit code literal passed"
        );
    }

    // FINDING 1 (2026-12-11 round). A group qualifies by its whole
    // membership: two 12-letter constants charged by the first pass must not
    // hide a third, 63-letter constant in the second pass.
    #[test]
    fn an_uncharged_third_letter_chunk_is_still_counted() {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        let chunk = |n: usize, len: usize| -> String {
            (0..len)
                .map(|i| alphabet[(n * 7 + i) % alphabet.len()] as char)
                .collect()
        };
        let mut src = String::new();
        for n in 0..16 {
            src.push_str(&format!(
                "const A{n}: &str = \"{}\"; const B{n}: &str = \"{}\";\n",
                chunk(n * 2, 12),
                chunk(n * 2 + 1, 12)
            ));
            // Longer than MAX_LITERAL_GAP: only the identifier-padding pass
            // can group the chunks across it.
            src.push_str("PADPADPADPADPADPADPADPADPADPADPADPADPAD\n");
            src.push_str(&format!("const S{n}: &str = \"{}\";\n", chunk(n, 63)));
            // Longer than the gap even once identifier text is padding, so
            // each S is alone with its already-charged pair.
            src.push_str(&"+".repeat(33));
            src.push('\n');
        }
        let (_, base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "the third letter chunk was dropped ({base64} bytes)"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "16 sections of two charged constants hid a 63-letter constant each"
        );
    }

    // FINDING 2 (2026-12-11 round) and FINDING 13's documented rule. One
    // `\x00` must not take its neighbours' `0x` digits out of the whole-file
    // total, and the per-run digit limit is what refuses a 514-digit array
    // even when both whole-file totals are under their budgets.
    #[test]
    fn one_escape_does_not_hide_the_zero_x_total() {
        let mut src = String::new();
        for _ in 0..17 {
            let mut line = String::from("[\\x00");
            for b in 1..256u32 {
                line.push_str(&format!(", 0x{b:02x}"));
            }
            line.push_str("]\n");
            src.push_str(&line);
        }
        let (longest, total) = super::hex_literal_profile(Kind::Rust, src.as_bytes());
        assert_eq!(longest, 512, "the mixed run's digit count");
        assert!(
            total > MAX_HEX_LITERAL_BYTES,
            "one \\x00 blinded the 0x total ({total} bytes)"
        );
        assert!(
            !check("src/h.rs", src.as_bytes()).is_empty(),
            "17 mixed \\x/0x arrays passed"
        );
        // A pure escape run is escaped text, not 0x literal data.
        assert_eq!(
            super::hex_literal_profile(Kind::Rust, b"let b = \"\\x00\\x01\";\n").1,
            0
        );

        // The per-run rule, exactly: 257 `0x` bytes are 514 digits.
        let array: Vec<String> = (0..257).map(|b| format!("0x{b:02x}")).collect();
        let src = format!("const A: [u8; 257] = [{}];\n", array.join(", "));
        assert!(super::hex_literal_profile(Kind::Rust, src.as_bytes()).0 > MAX_ENCODED_RUN);
        assert!(
            !check("src/h.rs", src.as_bytes()).is_empty(),
            "a 257-byte 0x array passed"
        );
        // A 300-byte `\x` string is 600 hex digits.
        let escapes: String = (0..300).map(|b| format!("\\x{:02x}", b % 256)).collect();
        let src = format!("const B: &[u8] = b\"{escapes}\";\n");
        assert!(super::hex_literal_profile(Kind::Rust, src.as_bytes()).0 > MAX_ENCODED_RUN);
        assert!(
            !check("src/h.rs", src.as_bytes()).is_empty(),
            "a 300-byte \\x string passed"
        );
    }

    // FINDING 3 (2026-12-11 round). A dump carrying a log's line prefix
    // (`# 00000000: ...`) is the same dump: the prefix must not be read as a
    // hex group that fails the shape test.
    #[test]
    fn prefixed_dumps_count_like_bare_ones() {
        let data: Vec<u8> = (0..2048).map(|i| i as u8).collect();
        let groups = |chunk: &[u8]| {
            chunk
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut bare = String::new();
        let mut prefixed = String::new();
        for (n, chunk) in data.chunks(16).enumerate() {
            bare.push_str(&format!("{:08x}: {}\n", n * 16, groups(chunk)));
            prefixed.push_str(&format!("# {:08x}: {}\n", n * 16, groups(chunk)));
        }
        assert_eq!(
            super::dump_line_bytes(prefixed.lines().next().unwrap().as_bytes(), false),
            Some(16),
            "the prefixed address line was not read as a dump"
        );
        assert!(!check("notes.txt", bare.as_bytes()).is_empty());
        assert!(
            !check("notes.txt", prefixed.as_bytes()).is_empty(),
            "a prefixed 2 KB xxd dump passed"
        );
        // The same lines inside one literal are read by the literal path.
        let quoted = format!(
            "const D: &str = \"{}\";\n",
            prefixed.trim_end().replace('\n', "\\n")
        );
        assert!(
            quoted_short_byte_count(quoted.as_bytes()).0 > MAX_HEX_BYTES,
            "a prefixed dump inside a literal counted nothing"
        );
        assert!(!check("src/d.rs", quoted.as_bytes()).is_empty());
    }

    // FINDING 4 (2026-12-11 round). A one-character token is punctuation:
    // appending ` !` must not free a line of separated payload groups.
    #[test]
    fn a_one_character_token_does_not_free_a_separated_line() {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let groups: Vec<String> = (0..44)
            .map(|n| {
                let mut group: Vec<u8> = (0..62)
                    .map(|i| alphabet[(i + n) % alphabet.len()])
                    .collect();
                group[0] = b'A';
                group[1] = b'a';
                group[2] = b'0';
                String::from_utf8(group).unwrap()
            })
            .collect();
        let line = format!("{} weY=", groups.join(" "));
        for suffix in ["", " !"] {
            let src = format!("const DATA: &str = \"{line}{suffix}\";\n");
            let (_, base64) = quoted_short_byte_count(src.as_bytes());
            assert!(
                base64 > MAX_BASE64_BYTES,
                "a one-character token freed the line (suffix {suffix:?}, {base64} bytes)"
            );
            assert!(
                !check("src/data.rs", src.as_bytes()).is_empty(),
                "the chunked literal passed (suffix {suffix:?})"
            );
        }
    }

    // FINDING 5 (2026-12-11 round). The one-failure allowance is a *short*
    // remainder. A 63-letter failing group is payload and must be counted,
    // not treated as the remainder.
    #[test]
    fn long_failures_in_a_separated_line_are_payload() {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        let mut src = String::new();
        for n in 0..25 {
            let chunk: String = (0..63)
                .map(|i| alphabet[(n * 5 + i) % alphabet.len()] as char)
                .collect();
            src.push_str(&format!("const L{n}: &str = \"{chunk} a1 b1\";\n"));
        }
        let (_, base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "long failing groups were left uncounted ({base64} bytes)"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "25 lines of a 63-letter group beside a1 b1 passed"
        );
    }

    // FINDING 6 (2026-12-11 round). A quoted line of base64url characters
    // with `_` is payload at 32 characters, even without `-` or mixed case.
    #[test]
    fn short_base64url_literals_with_underscore_count_at_scale() {
        let mut src = String::new();
        for n in 0..640 {
            src.push_str(&format!("const U{n}: &str = \"{}_\";\n", "A".repeat(62)));
        }
        let (_, base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "640 underscore-ended base64url lines counted {base64} bytes"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "640 underscore-ended base64url lines passed"
        );
        // Short names with `_` stay free: the floor is what marks payload.
        for name in ["s_add_u32", "IID_IDXGIAdapter", "MAX_ENCODED_RUN"] {
            let src = format!("const N: &str = \"{name}\";\n");
            assert_eq!(
                quoted_short_byte_count(src.as_bytes()).1,
                0,
                "{name} was charged as base64url payload"
            );
            assert!(check("src/names.rs", src.as_bytes()).is_empty(), "{name}");
        }
    }

    // FINDING 7 (2026-12-11 round). A literal line of 100 letter-only groups
    // has no digit to qualify each group, but it is still a split payload:
    // the long failing groups feed the letter-group pass.
    #[test]
    fn letter_only_groups_in_one_literal_count() {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        let groups: Vec<String> = (0..100)
            .map(|n| {
                (0..63)
                    .map(|i| alphabet[(n * 3 + i) % alphabet.len()] as char)
                    .collect()
            })
            .collect();
        let src = format!("const D: &str = \"{}\";\n", groups.join(" "));
        let (_, base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "100 letter-only groups in one literal counted {base64} bytes"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "100 letter-only groups in one literal passed"
        );
    }

    // FINDING 8 (2026-12-11 round). Payload split into runs just under each
    // per-run floor: 31-byte 0x arrays, 511-digit decimal arrays, and bare
    // 63-character hex lines.
    #[test]
    fn sub_floor_aggregates_add_up() {
        // 133 arrays of 31 `0x` bytes: 62-digit runs, under the old 64.
        let mut src = String::new();
        for n in 0..133 {
            let vals: Vec<String> = (0..31)
                .map(|i| format!("0x{:02x}", (n + i) % 256))
                .collect();
            src.push_str(&format!(
                "const A{n}: [u8; 31] = [{}];\n",
                vals.join(", ")
            ));
        }
        let (_, total) = super::hex_literal_profile(Kind::Rust, src.as_bytes());
        assert!(
            total > MAX_HEX_LITERAL_BYTES,
            "133 31-byte 0x arrays totalled {total} bytes"
        );
        assert!(
            !check("src/h.rs", src.as_bytes()).is_empty(),
            "133 31-byte 0x arrays passed"
        );

        // 21 comma-separated decimal arrays of 511 digits: under the old 512.
        let mut values: Vec<String> = vec!["7".to_owned()];
        for i in 0..255 {
            values.push(format!("{:02}", 10 + i % 90));
        }
        assert_eq!(values.iter().map(String::len).sum::<usize>(), 511);
        let list = values.join(", ");
        let src: String = (0..21)
            .map(|n| format!("const N{n}: [u16; {}] = [{list}];\n", values.len()))
            .collect();
        let total = super::numeric_profile(Kind::Rust, src.as_bytes()).1;
        assert!(
            total > MAX_NUMERIC_TOTAL,
            "21 511-digit decimal arrays totalled {total} digits"
        );
        assert!(
            !check("src/n.rs", src.as_bytes()).is_empty(),
            "21 511-digit decimal arrays passed"
        );

        // 130 bare 63-character hex lines: under the old 64-character floor.
        let lines: Vec<String> = (0..130)
            .map(|n| {
                (0..63)
                    .map(|i| {
                        "0123456789abcdef".as_bytes()[(n * 7 + i * 3) % 16] as char
                    })
                    .collect()
            })
            .collect();
        let src = format!("{}\n", lines.join("\n"));
        assert!(
            super::hex_byte_count("notes.txt", src.as_bytes()) > MAX_HEX_BYTES,
            "130 bare 63-character hex lines stayed under the budget"
        );
        assert!(
            !check("notes.txt", src.as_bytes()).is_empty(),
            "130 bare 63-character hex lines passed"
        );
    }

    // FINDING 9 (2026-12-11 round). Digits inside a code string literal are
    // numeric payload: 4,096 byte values in one literal counted zero. Prose
    // digits stay prose.
    #[test]
    fn quoted_decimal_lists_count_as_numeric_payload() {
        let values: Vec<String> = (0..4096).map(|i| (i % 256).to_string()).collect();
        let src = format!("const D: &str = \"{}\";\n", values.join(", "));
        let longest = super::numeric_profile(Kind::Rust, src.as_bytes()).0;
        assert!(
            longest > super::MAX_NUMERIC_RUN,
            "the quoted decimal list counted {longest} digits in one run"
        );
        assert!(
            !check("src/d.rs", src.as_bytes()).is_empty(),
            "4,096 quoted decimal byte values passed"
        );

        let prose = format!("# Notes\n\nThe placeholder list is {}.\n", vec!["1"; 1030].join(", "));
        assert_eq!(
            super::numeric_profile(Kind::Markdown, prose.as_bytes()).0,
            0,
            "1,030 prose digits were counted as a numeric run"
        );
        assert!(check("docs/notes.md", prose.as_bytes()).is_empty());
    }

    // FINDING 10 (2026-12-11 round). A 64-character group inside a literal is
    // one whole-file payload run; the dump line reader must not charge it a
    // second time at its decoded size, or 576 bytes fail as 1,152.
    #[test]
    fn a_whole_file_run_is_charged_once() {
        let mut src = String::new();
        for n in 0..9 {
            let h1: String = (0..32).map(|i| format!("{:02x}", (n * 13 + i) % 256)).collect();
            let h2: String = (0..32)
                .map(|i| format!("{:02x}", (n * 7 + i + 100) % 256))
                .collect();
            src.push_str(&format!("const H{n}: &[&str] = &[\"{h1} {h2}\"];\n"));
        }
        assert_eq!(
            super::hex_byte_count("src/h.rs", src.as_bytes()),
            576,
            "18 64-character runs decode to 576 bytes"
        );
        assert_eq!(
            quoted_short_byte_count(src.as_bytes()).0,
            0,
            "the dump reader charged the whole-file runs again"
        );
        assert!(
            check("src/h.rs", src.as_bytes()).is_empty(),
            "a 576-byte file was refused as 1,152"
        );
    }

    /// 100 space-separated 62-character payload groups inside one literal.
    fn separated_groups(alphabet: &[u8]) -> Vec<String> {
        (0..100)
            .map(|n| {
                let mut group: Vec<u8> = (0..62)
                    .map(|i| alphabet[(i * 37 + n) % alphabet.len()])
                    .collect();
                group[0] = b'A';
                group[1] = b'a';
                group[2] = b'0';
                String::from_utf8(group).unwrap()
            })
            .collect()
    }

    // FINDING 11 (2026-12-11 r13 round). Punctuation attached to the last
    // group (`...weY=!`) is not part of the group: it must not free the line.
    // The control (the same payload with `weY=`) was refused as 4,600 bytes.
    #[test]
    fn punctuation_attached_to_a_group_does_not_free_the_line() {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let groups = separated_groups(alphabet);
        let src = format!("const DATA: &str = \"{} weY=!\";\n", groups.join(" "));
        let (_, base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "punctuation attached to the remainder freed the line ({base64} bytes)"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "a chunked literal with `weY=!` passed"
        );
    }

    // FINDING 12 (2026-12-11 r13 round). A token that is punctuation only
    // (` !!`) is ignored, not a group and not a reason to skip the line.
    #[test]
    fn a_punctuation_only_token_does_not_free_the_line() {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let groups = separated_groups(alphabet);
        let src = format!("const DATA: &str = \"{} weY= !!\";\n", groups.join(" "));
        let (_, base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "a punctuation-only token freed the line ({base64} bytes)"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "a chunked literal with ` !!` appended passed"
        );
    }

    // FINDING 13 (2026-12-11 r13 round). Base64url's `-` and `_` are payload
    // inside a separated line too: 100 space-separated 62-character groups
    // holding both characters counted zero when the group test read only
    // `is_payload`. The pieces between `-` and `_` fail the digit-and-letter
    // test on their own, so a reader without `is_b64_char` rejects the line.
    #[test]
    fn base64url_separated_groups_count() {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let groups: Vec<String> = (0..100)
            .map(|n| {
                let tail: String = (0..53)
                    .map(|i| alphabet[(i * 29 + n) % alphabet.len()] as char)
                    .collect();
                format!("Aa0aa-bb_{tail}")
            })
            .collect();
        let src = format!("const DATA: &str = \"{}\";\n", groups.join(" "));
        let (_, base64) = quoted_short_byte_count(src.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "100 base64url groups counted {base64} bytes"
        );
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "100 space-separated base64url groups passed"
        );
    }

    // FINDING 14 (2026-12-11 r13 round). A log line's timestamp prefix is not
    // a column: an address column may follow it, and without one the hex run
    // at the end of the line is the dump. 64 such lines of each shape are
    // 1,024 bytes, exactly the budget; the two together are 2,048 and are
    // refused, so each reader alone leaves the test red.
    #[test]
    fn timestamp_prefixed_dumps_count() {
        let bytes: Vec<u8> = (0..2048).map(|i| (i * 7 + 3) as u8).collect();
        let pairs = |chunk: &[u8]| {
            chunk
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut with_gutter = String::new();
        let mut without_address = String::new();
        for (n, chunk) in bytes[..1024].chunks(16).enumerate() {
            with_gutter.push_str(&format!(
                "2026-12-11 12:00:00.123 {:08x}: {}  ................\n",
                n * 16,
                pairs(chunk)
            ));
        }
        for chunk in bytes[1024..].chunks(16) {
            without_address.push_str(&format!("2026-12-11 12:00:00.123 {}\n", pairs(chunk)));
        }
        assert_eq!(
            super::dump_line_bytes(with_gutter.lines().next().unwrap().as_bytes(), false),
            Some(16),
            "an address column after a timestamp prefix was not read as a dump"
        );
        assert_eq!(
            super::dump_line_bytes(without_address.lines().next().unwrap().as_bytes(), false),
            Some(16),
            "a timestamp prefix before the hex columns was not stripped"
        );
        assert!(
            check("notes.txt", with_gutter.as_bytes()).is_empty(),
            "64 timestamped xxd lines alone exceed the 1,024-byte budget"
        );
        assert!(
            check("notes.txt", without_address.as_bytes()).is_empty(),
            "64 timestamped bare lines alone exceed the 1,024-byte budget"
        );
        let both = format!("{with_gutter}{without_address}");
        assert!(
            !check("notes.txt", both.as_bytes()).is_empty(),
            "128 timestamp-prefixed dump lines (2,048 bytes) passed"
        );
    }

    // FINDING 15 (2026-12-11 r13 round). 1,030 eight-digit `0x` literals
    // joined by `+` were 1,030 runs under the 32-digit whole-file floor and
    // carried 4,120 bytes. A value-joining operator keeps one run, so the
    // per-run limit reads the chain.
    #[test]
    fn chained_zero_x_literals_are_one_run() {
        for join in [" + ", " | ", " & ", " ^ "] {
            let vals: Vec<String> = (0..1030)
                .map(|i| format!("0x{:08x}", 0x1234_0000u32 + i))
                .collect();
            let src = format!("pub const D: u64 = {};\n", vals.join(join));
            let (run, _) = super::hex_literal_profile(Kind::Rust, src.as_bytes());
            assert!(
                run > MAX_ENCODED_RUN,
                "a {join:?}-joined chain counted {run} digits in one run"
            );
            assert!(
                !check("src/h.rs", src.as_bytes()).is_empty(),
                "a {join:?}-joined 0x chain passed"
            );
        }
    }

    // FINDING 16 (2026-12-11 r13 round). A quoted decimal list joined by
    // semicolons (`"77; 90; ..."`, 18,738 bytes) counted zero because `;`
    // broke every run. Semicolons separate groups elsewhere, so the numeric
    // reader keeps the run too, in a literal and in an initializer.
    #[test]
    fn semicolon_separated_quoted_decimals_count() {
        let values: Vec<String> = (0..4096).map(|i| ((i * 13 + 7) % 256).to_string()).collect();
        let list = values.join("; ");
        let src = format!("const D: &str = \"{list}\";\n");
        let longest = super::numeric_profile(Kind::Rust, src.as_bytes()).0;
        assert!(
            longest > super::MAX_NUMERIC_RUN,
            "a quoted semicolon list counted {longest} digits in one run"
        );
        assert!(
            !check("src/d.rs", src.as_bytes()).is_empty(),
            "4,096 quoted decimal values joined by `; ` passed"
        );
        let bare = format!("const D: [u8; 4096] = [{list}];\n");
        let longest = super::numeric_profile(Kind::Rust, bare.as_bytes()).0;
        assert!(
            longest > super::MAX_NUMERIC_RUN,
            "a semicolon initializer counted {longest} digits in one run"
        );
        assert!(
            !check("src/d.rs", bare.as_bytes()).is_empty(),
            "4,096 decimal values joined by `; ` in an array passed"
        );
    }

    /// The numbers in [`super::quoted_short_byte_count_kind`]'s doc comment
    /// were taken with this. Run it after changing a counter:
    /// `cargo test -p xtask measure_tree_maxima -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn measure_tree_maxima() {
        let root = crate::workspace_root();
        let files = super::list_files(&root, false).unwrap();
        struct Row {
            path: String,
            len: usize,
            short_hex: usize,
            short_base64: usize,
            whole_hex: usize,
            whole_base64: usize,
            escaped: usize,
            encoded: usize,
            hex_lit_run: usize,
            hex_lit_total: usize,
            numeric: usize,
            numeric_total: usize,
        }
        let mut rows = Vec::new();
        for path in &files {
            let Ok(content) = std::fs::read(root.join(path)) else {
                continue;
            };
            if content.contains(&0) {
                continue;
            }
            let kind = super::kind_of(path);
            let (short_hex, short_base64) = super::quoted_short_byte_count_kind(kind, &content);
            let (hex_lit_run, hex_lit_total) = super::hex_literal_profile(kind, &content);
            let (numeric, numeric_total) = super::numeric_profile(kind, &content);
            rows.push(Row {
                path: path.clone(),
                len: content.len(),
                short_hex,
                short_base64,
                whole_hex: super::hex_byte_count(path, &content),
                whole_base64: super::base64_byte_count(&content)
                    + super::base64url_byte_count(&content),
                escaped: super::escaped_byte_count(&content),
                encoded: super::longest_encoded_run(&content).unwrap_or(0),
                hex_lit_run,
                hex_lit_total,
                numeric,
                numeric_total,
            });
        }
        let print = |what: &str, key: fn(&Row) -> usize| {
            let mut top: Vec<&Row> = rows
                .iter()
                .filter(|r| !r.path.contains("/bcpack_goldens/"))
                .collect();
            top.sort_unstable_by_key(|r| std::cmp::Reverse(key(r)));
            println!("{what}, outside the goldens:");
            for row in top.iter().take(5) {
                println!(
                    "  {:>8}  {} ({} bytes)",
                    key(row),
                    row.path,
                    row.len
                );
            }
        };
        println!(
            "{} files ({} binary or unreadable skipped)",
            files.len(),
            files.len() - rows.len()
        );
        print("short hex", |r| r.short_hex);
        print("short base64", |r| r.short_base64);
        print(
            "short hex + whole-file hex (the enforced budget)",
            |r| r.short_hex + r.whole_hex,
        );
        print("whole-file hex", |r| r.whole_hex);
        print(
            "short base64 + whole-file base64 (the enforced budget)",
            |r| r.short_base64 + r.whole_base64,
        );
        print("whole-file base64", |r| r.whole_base64);
        print("escaped bytes", |r| r.escaped);
        print("longest encoded run", |r| r.encoded);
        print("longest 0x-literal run", |r| r.hex_lit_run);
        print(
            &format!(
                "whole-file 0x total (runs >= {}, digits/2)",
                super::ZERO_X_TOTAL_FLOOR
            ),
            |r| r.hex_lit_total,
        );
        print("longest numeric run", |r| r.numeric);
        print(
            &format!(
                "whole-file numeric total (runs >= {})",
                super::NUMERIC_TOTAL_FLOOR
            ),
            |r| r.numeric_total,
        );
        let show_runs = |label: &str, path: &str, mut runs: Vec<usize>| {
            runs.sort_unstable();
            println!("{label} runs at or above the floor in {path}: {runs:?}");
        };
        if let Some(row) = rows.iter().max_by_key(|r| r.numeric_total) {
            let content = std::fs::read(root.join(&row.path)).unwrap();
            let mut runs = super::numeric_runs(super::kind_of(&row.path), &content);
            runs.retain(|&digits| digits >= super::NUMERIC_TOTAL_FLOOR);
            show_runs("numeric", &row.path, runs);
        }
        if let Some(row) = rows.iter().max_by_key(|r| r.hex_lit_total) {
            let content = std::fs::read(root.join(&row.path)).unwrap();
            let runs: Vec<usize> = super::hex_literal_runs(super::kind_of(&row.path), &content)
                .into_iter()
                .filter(|r| r.zero_x > 0 && r.digits >= super::ZERO_X_TOTAL_FLOOR)
                .map(|r| r.digits)
                .collect();
            show_runs("0x literal", &row.path, runs);
        }
        let golden = "crates/lvinux-formats/src/bcpack_goldens/bc6.rs";
        if let Some(row) = rows.iter().find(|r| r.path == golden) {
            println!(
                "{golden}: {} bytes, whole-file hex {}, short-literal hex {}",
                row.len, row.whole_hex, row.short_hex
            );
        }
        for name in ["bc1", "bc2", "bc3", "bc4", "bc5", "bc6", "bc7"] {
            let path = format!("crates/lvinux-formats/src/bcpack_goldens/{name}.rs");
            if let Some(row) = rows.iter().find(|r| r.path == path) {
                println!(
                    "{name}: {} bytes, whole-file hex {}, short-literal hex {}, short base64 {}, in all {}",
                    row.len,
                    row.whole_hex,
                    row.short_hex,
                    row.short_base64,
                    row.whole_hex + row.short_hex
                );
            }
        }
    }

    /// The standard base64 alphabet, built rather than spelled so the test
    /// source does not itself carry a 64-character base64-looking run.
    fn b64_alphabet() -> Vec<u8> {
        (b'A'..=b'Z')
            .chain(b'a'..=b'z')
            .chain(b'0'..=b'9')
            .chain(*b"+/")
            .collect()
    }

    // FINDING 1 (2026-12-11 r14 round). One short remainder is allowed in a
    // separated-payload line, but extra short failing tokens must not free the
    // qualified groups: 44 62-character groups plus `weY=` counted 2,024 bytes
    // (refused), and the same with ` aa` appended counted zero. 25 such lines
    // are a 70 KB file carrying about 51 KB of payload.
    #[test]
    fn extra_short_failing_tokens_do_not_free_separated_groups() {
        let alphabet = b64_alphabet();
        let groups: Vec<String> = (0..44)
            .map(|n| {
                let mut group: Vec<u8> = (0..62)
                    .map(|i| alphabet[(i + n) % alphabet.len()])
                    .collect();
                group[0] = b'A';
                group[1] = b'a';
                group[2] = b'0';
                String::from_utf8(group).unwrap()
            })
            .collect();
        let one = format!("const DATA: &str = \"{} weY= aa\";\n", groups.join(" "));
        let (_, base64) = quoted_short_byte_count(one.as_bytes());
        assert!(
            base64 > MAX_BASE64_BYTES,
            "a second short failing token freed the line ({base64} bytes)"
        );
        assert!(
            !check("src/data.rs", one.as_bytes()).is_empty(),
            "44 payload groups with `weY= aa` passed"
        );
        let mut many = String::new();
        for n in 0..25 {
            many.push_str(&format!(
                "const D{n}: &str = \"{} weY= aa\";\n",
                groups.join(" ")
            ));
        }
        assert!(many.len() >= 70_000, "fixture is only {} bytes", many.len());
        assert!(
            !check("src/data.rs", many.as_bytes()).is_empty(),
            "25 lines of 44 payload groups with `weY= aa` passed"
        );
        // Ordinary prose with two incidental digit-bearing names stays free:
        // short groups below payload scale are names, not chunks.
        let prose = "const NOTE: &str = \"Retry adapter3 after error2 at offset 64\";\n";
        assert_eq!(
            quoted_short_byte_count(prose.as_bytes()).1,
            0,
            "prose was charged as a separated payload line"
        );
        assert!(check("src/note.rs", prose.as_bytes()).is_empty());
        // The same shape at payload scale: three digit-bearing identifiers of
        // 17, 23 and 33 characters, only the last at the 32-character group
        // floor, with two short failing words. The old dominance clause
        // charged this ordinary literal 54 base64 bytes (2026-12-11 r16);
        // only groups at the bare-group floor count now. Built at run time so
        // this file's own scan does not carry the identifiers.
        let name = |len: usize, initial: u8| -> String {
            std::iter::once(initial as char)
                .chain(std::iter::once('0'))
                .chain(std::iter::repeat_n('x', len - 2))
                .collect()
        };
        let identifiers = format!(
            "const P: &str = \"{} {} and {} is\";\n",
            name(17, b'A'),
            name(23, b'B'),
            name(33, b'C')
        );
        assert_eq!(
            quoted_short_byte_count(identifiers.as_bytes()).1,
            0,
            "multi-identifier prose was charged as a separated payload line"
        );
        assert!(
            check("src/note.rs", identifiers.as_bytes()).is_empty(),
            "multi-identifier prose was refused"
        );
        // The sub-32 shape: the same identifiers with the last one below the
        // floor. The words between them still break the run, so the line stays
        // free — the discriminator is the run, not the 32-character floor
        // (2026-12-11 r17).
        let sub32 = format!(
            "const Q: &str = \"{} {} and {} is\";\n",
            name(17, b'A'),
            name(23, b'B'),
            name(31, b'C')
        );
        assert_eq!(
            quoted_short_byte_count(sub32.as_bytes()).1,
            0,
            "sub-32 identifiers separated by words were charged"
        );
        assert!(check("src/note.rs", sub32.as_bytes()).is_empty());
        // Three consecutive sub-32 groups of 31 characters are a payload run:
        // 93 characters, 69 bytes, whatever short tokens follow.
        let run = format!(
            "const R: &str = \"{} {} {} aa bb\";\n",
            name(31, b'A'),
            name(31, b'B'),
            name(31, b'C')
        );
        assert_eq!(
            quoted_short_byte_count(run.as_bytes()).1,
            69,
            "a consecutive sub-32 run charged the wrong total"
        );
        let mut runs = String::new();
        for n in 0..20 {
            runs.push_str(&format!(
                "const R{n}: &str = \"{} {} {} aa bb\";\n",
                name(31, b'A'),
                name(31, b'B'),
                name(31, b'C')
            ));
        }
        assert!(
            !check("src/note.rs", runs.as_bytes()).is_empty(),
            "20 lines of a consecutive sub-32 payload run passed"
        );
    }

    // FINDING (2026-12-11 r17). The 32-character floor added for the r16
    // three-identifier false positive freed sub-32 payload groups: 100
    // 31-character groups plus `aa bb` left payload_groups at zero and
    // short_failures at two, so 20 lines (about 64 KB, 46,000 bytes decoded)
    // charged nothing.
    #[test]
    fn sub32_separated_groups_are_payload() {
        let alphabet = b64_alphabet();
        let groups: Vec<String> = (0..100)
            .map(|n| {
                let mut group: Vec<u8> = (0..31)
                    .map(|i| alphabet[(i * 5 + n) % alphabet.len()])
                    .collect();
                group[0] = b'A';
                group[1] = b'0' + (n % 10) as u8;
                group[2] = b'z';
                String::from_utf8(group).unwrap()
            })
            .collect();
        let joined = groups.join(" ");
        let line = format!("const D: &str = \"{joined} aa bb\";\n");
        let (_, one) = quoted_short_byte_count(line.as_bytes());
        assert_eq!(
            one, 2_300,
            "one 31-character payload line charged the wrong total"
        );
        assert!(
            !check("src/data.rs", line.as_bytes()).is_empty(),
            "a 31-character payload line passed"
        );
        let mut many = String::new();
        for n in 0..20 {
            many.push_str(&format!("const D{n}: &str = \"{joined} aa bb\";\n"));
        }
        assert!(many.len() > 64_000, "fixture is only {} bytes", many.len());
        let (_, base64) = quoted_short_byte_count(many.as_bytes());
        assert_eq!(
            base64, 46_000,
            "20 31-character payload lines charged the wrong total"
        );
        assert!(
            !check("src/data.rs", many.as_bytes()).is_empty(),
            "20 lines of 31-character groups with `aa bb` passed"
        );
        // A decoy run with more groups but fewer characters must not hide the
        // payload run: three 31-character groups carry 93 characters, while
        // `a1 b2 c3 d4` is four groups carrying eight (2026-12-11 r17 round 2).
        let decoy = format!(
            "const X: &str = \"{} {} {} ww a1 b2 c3 d4 aa bb\";\n",
            groups[0], groups[1], groups[2]
        );
        let (_, one_decoy) = quoted_short_byte_count(decoy.as_bytes());
        assert_eq!(one_decoy, 69, "a decoy run hid the payload run on one line");
        let mut decoys = String::new();
        for n in 0..20 {
            decoys.push_str(&format!(
                "const X{n}: &str = \"{} {} {} ww a1 b2 c3 d4 aa bb\";\n",
                groups[0], groups[1], groups[2]
            ));
        }
        assert!(
            !check("src/data.rs", decoys.as_bytes()).is_empty(),
            "20 decoy lines hid the payload run"
        );
    }

    // FINDING (2026-12-11 r17 round 2). Dominance is dilutable: 100
    // 31-character groups plus 1,551 `aa` words (about 157 KB, 46,000 bytes
    // decoded) charged zero because the short tokens outweighed the run. Every
    // eligible run counts, so dilution cannot free it.
    #[test]
    fn sub32_dilution_does_not_free_a_run() {
        let alphabet = b64_alphabet();
        let groups: Vec<String> = (0..100)
            .map(|n| {
                let mut group: Vec<u8> = (0..31)
                    .map(|i| alphabet[(i * 5 + n) % alphabet.len()])
                    .collect();
                group[0] = b'A';
                group[1] = b'0' + (n % 10) as u8;
                group[2] = b'z';
                String::from_utf8(group).unwrap()
            })
            .collect();
        let joined = groups.join(" ");
        let words = "aa ".repeat(1_551);
        let words = words.trim_end();
        let mut many = String::new();
        for n in 0..20 {
            many.push_str(&format!("const D{n}: &str = \"{joined} {words}\";\n"));
        }
        assert!(many.len() > 150_000, "fixture is only {} bytes", many.len());
        let (_, base64) = quoted_short_byte_count(many.as_bytes());
        assert_eq!(base64, 46_000, "dilution freed the payload run");
        assert!(
            !check("src/data.rs", many.as_bytes()).is_empty(),
            "a diluted payload line passed"
        );
    }

    // FINDING 2 (2026-12-11 r14 round). A line that intersects a literal was
    // skipped by the bare-dump reader, and the literal path only reads the
    // literal's own lines. A real 2,048-byte xxd dump in a .txt whose gutter
    // holds two 0x22 bytes per line paired those quotes into a "literal" and
    // counted zero; 128 lines of `let s = "x"; <16 hex groups>` did the same.
    #[test]
    fn bare_hex_dumps_beside_literals_count() {
        let chunk = [
            0x4du8, 0x5a, 0x90, 0x00, 0x03, 0x22, 0x41, 0x42, 0x43, 0x44, 0x45, 0x22, 0x46,
            0x47, 0x48, 0x49,
        ];
        let hex = |chunk: &[u8]| {
            chunk
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let gutter = |chunk: &[u8]| {
            chunk
                .iter()
                .map(|&b| {
                    if (0x20..0x7f).contains(&b) {
                        b as char
                    } else {
                        '.'
                    }
                })
                .collect::<String>()
        };
        let mut dump = String::new();
        for n in 0..128 {
            dump.push_str(&format!(
                "{:08x}: {}  {}\n",
                n * 16,
                hex(&chunk),
                gutter(&chunk)
            ));
        }
        assert!(
            !check("notes.txt", dump.as_bytes()).is_empty(),
            "a 2,048-byte xxd dump with quotes in its gutter passed"
        );
        let mut code = String::new();
        for n in 0..128 {
            code.push_str(&format!("let s{n} = \"x\"; {}\n", hex(&chunk)));
        }
        assert!(
            !check("src/dump.rs", code.as_bytes()).is_empty(),
            "128 lines of a literal plus 16 bare hex groups passed"
        );
        // A copied line prefix need not carry punctuation: `data` is all
        // base64 characters, so the old prefix guard rejected the line and
        // freed every word-prefixed dump (2026-12-11 r16). The dump shape is
        // built at run time; only the word and the format string are source.
        let prefixed = format!("let s = \"data {}\";\n", hex(&chunk));
        assert_eq!(
            quoted_short_byte_count(prefixed.as_bytes()).0,
            16,
            "a word-prefixed dump line was not counted"
        );
        let mut prefixed_dump = String::new();
        for n in 0..128 {
            prefixed_dump.push_str(&format!("let s{n} = \"data {}\";\n", hex(&chunk)));
        }
        assert!(
            !check("src/dump.rs", prefixed_dump.as_bytes()).is_empty(),
            "128 lines of a word-prefixed dump passed"
        );
        let mut bare_prefixed = String::new();
        for _ in 0..128 {
            bare_prefixed.push_str(&format!("data {}\n", hex(&chunk)));
        }
        assert!(
            !check("notes.txt", bare_prefixed.as_bytes()).is_empty(),
            "128 bare word-prefixed dump lines passed"
        );
        // The address column may follow the word prefix, with its colon.
        let addressed = format!("let s = \"data 00000000: {}\";\n", hex(&chunk));
        assert_eq!(
            quoted_short_byte_count(addressed.as_bytes()).0,
            16,
            "a word-prefixed dump with an address column was not counted"
        );
        // Without the colon the address is one more hex group in the run; it
        // is over-counted, never freed.
        let addressed_bare = format!("let s = \"data 00000000 {}\";\n", hex(&chunk));
        assert!(
            quoted_short_byte_count(addressed_bare.as_bytes()).0 >= 16,
            "a word-prefixed dump with a colonless address column was not counted"
        );
        // A longer all-letter prefix word (`timestamp`, 9 letters) is as much
        // a copied label as `data`; the 8-letter bound freed it (2026-12-11
        // r17). `data1` holds a digit, so it stays a payload chunk, not a
        // prefix.
        let stamped = format!("let s = \"timestamp {}\";\n", hex(&chunk));
        assert_eq!(
            quoted_short_byte_count(stamped.as_bytes()).0,
            16,
            "a 9-letter word-prefixed dump line was not counted"
        );
        let mut stamped_dump = String::new();
        for n in 0..128 {
            stamped_dump.push_str(&format!("let s{n} = \"timestamp {}\";\n", hex(&chunk)));
        }
        assert!(
            !check("src/dump.rs", stamped_dump.as_bytes()).is_empty(),
            "128 lines of a 9-letter word-prefixed dump passed"
        );
        let mut stamped_bare = String::new();
        for _ in 0..128 {
            stamped_bare.push_str(&format!("timestamp {}\n", hex(&chunk)));
        }
        assert!(
            !check("notes.txt", stamped_bare.as_bytes()).is_empty(),
            "128 bare 9-letter word-prefixed dump lines passed"
        );
        // In bare text any token before the run is a label: bare hex groups
        // have no other reader, so `data1` (digit-bearing) and a 12-letter
        // label (`contentsdump`) must not free the dump (2026-12-11 r17
        // round 2).
        for label in ["data1", "contentsdump"] {
            let one = format!("{label} {}\n", hex(&chunk));
            assert_eq!(
                super::quoted_short_byte_count_kind(Kind::LineLocal, one.as_bytes()).0,
                16,
                "a bare dump behind `{label}` was not counted"
            );
            let mut text = String::new();
            for _ in 0..128 {
                text.push_str(&format!("{label} {}\n", hex(&chunk)));
            }
            assert!(
                !check("notes.txt", text.as_bytes()).is_empty(),
                "128 bare dumps behind `{label}` passed"
            );
            let mut commented = String::new();
            for _ in 0..128 {
                commented.push_str(&format!("// {label} {}\n", hex(&chunk)));
            }
            assert!(
                !check("src/dump.rs", commented.as_bytes()).is_empty(),
                "128 comment dumps behind `{label}` passed"
            );
            // Inside a string literal the same shape was charged by neither
            // reader: `data1`/`contentsdump` are payload chunks to the strict
            // prefix rule, and the dump's 2-character groups reset the sub-32
            // run, so the separated reader returned None (2026-12-11 r17
            // round 3). The literal path charges the dump when the run is a
            // real xxd row (eight bytes or more).
            let quoted = format!("let s = \"{label} {}\";\n", hex(&chunk));
            assert_eq!(
                quoted_short_byte_count(quoted.as_bytes()).0,
                16,
                "a literal dump behind `{label}` was not counted"
            );
            assert_eq!(
                super::quoted_short_byte_count_kind(Kind::LineLocal, quoted.as_bytes()).0,
                16,
                "a .txt literal dump behind `{label}` was not counted"
            );
            let mut literals = String::new();
            for n in 0..128 {
                literals.push_str(&format!("let s{n} = \"{label} {}\";\n", hex(&chunk)));
            }
            assert!(
                !check("src/dump.rs", literals.as_bytes()).is_empty(),
                "128 literal dumps behind `{label}` passed"
            );
            assert!(
                !check("notes.txt", literals.as_bytes()).is_empty(),
                "128 literal dumps behind `{label}` in a .txt passed"
            );
        }
    }

    // FINDING 3 (2026-12-11 r14 round). Bare 63-character base64 groups were
    // below the 64-character whole-file floor and outside every literal, so
    // 6,300 characters (4,725 bytes) counted zero in a .txt and in a `//`
    // comment, while the quoted control was refused as 4,700 bytes.
    #[test]
    fn bare_base64_groups_count() {
        let alphabet = b64_alphabet();
        let groups: Vec<String> = (0..100)
            .map(|n| {
                let mut group: Vec<u8> = (0..63)
                    .map(|i| alphabet[(i * 7 + n) % alphabet.len()])
                    .collect();
                group[0] = b'A';
                group[1] = b'a';
                group[2] = b'0';
                String::from_utf8(group).unwrap()
            })
            .collect();
        let joined = groups.join(" ");
        assert_eq!(joined.len(), 6_399, "fixture is {} characters", joined.len());
        let txt = format!("{joined}\n");
        assert!(
            !check("notes.txt", txt.as_bytes()).is_empty(),
            "6,399 bare base64 characters in a .txt passed"
        );
        let one_per_line = format!("{}\n", groups.join("\n"));
        assert!(
            !check("notes.txt", one_per_line.as_bytes()).is_empty(),
            "100 bare base64 groups, one per line, passed"
        );
        let comment = format!("// {joined}\n");
        assert!(
            !check("src/note.rs", comment.as_bytes()).is_empty(),
            "6,399 bare base64 characters in a comment passed"
        );
        // `//` is itself a base64 run: it flushed the block at every line
        // start, so 100 `// <63-char group>` lines (6,300 characters, 4,725
        // bytes) and a comma-separated list charged zero (2026-12-11 r16).
        let comment_per_line = format!(
            "{}\n",
            groups
                .iter()
                .map(|group| format!("// {group}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert_eq!(
            quoted_short_byte_count(comment_per_line.as_bytes()).1,
            4_725,
            "100 `// `-prefixed base64 groups, one per line, charged the wrong total"
        );
        assert!(
            !check("src/note.rs", comment_per_line.as_bytes()).is_empty(),
            "100 `// `-prefixed base64 groups, one per line, passed"
        );
        let comma_list = format!("{}\n", groups.join(", "));
        assert!(
            !check("notes.txt", comma_list.as_bytes()).is_empty(),
            "comma-separated bare base64 groups passed"
        );
        // A code file's comma separates arguments, not list entries: the same
        // two 63-character groups on one Rust line stay free, while a `.txt`
        // pair counts (94 bytes). Joining code commas charged 360 bytes of
        // `host.rs`'s digit-bearing identifiers and tipped its budget
        // (2026-12-11 r16).
        let pair = format!("let x = ({}, {});\n", groups[0], groups[1]);
        assert_eq!(
            quoted_short_byte_count(pair.as_bytes()).1,
            0,
            "a code-file comma joined two digit-bearing identifiers"
        );
        let pair_text = format!("{}, {}\n", groups[0], groups[1]);
        assert_eq!(
            super::quoted_short_byte_count_kind(Kind::LineLocal, pair_text.as_bytes()).1,
            94,
            "a comma-separated pair in a .txt charged the wrong total"
        );
        // Ordinary comments stay free: identifier-shaped runs are not groups.
        let prose = "// Retry adapter3 after error2 at offset 64, and again\n";
        assert!(
            check("src/note.rs", prose.as_bytes()).is_empty(),
            "an ordinary comment was charged as bare base64"
        );
    }

    // FINDING (2026-12-11 r17). The bare reader read only 32- to 63-character
    // groups, so 20 lines of 100 31-character groups (about 64 KB, 46,000
    // bytes decoded) outside every literal charged zero and passed.
    #[test]
    fn bare_sub32_groups_are_payload() {
        let alphabet = b64_alphabet();
        let groups: Vec<String> = (0..100)
            .map(|n| {
                let mut group: Vec<u8> = (0..31)
                    .map(|i| alphabet[(i * 5 + n) % alphabet.len()])
                    .collect();
                group[0] = b'A';
                group[1] = b'0' + (n % 10) as u8;
                group[2] = b'z';
                String::from_utf8(group).unwrap()
            })
            .collect();
        let joined = groups.join(" ");
        let mut many = String::new();
        for _ in 0..20 {
            many.push_str(&format!("{joined}\n"));
        }
        assert!(many.len() >= 64_000, "fixture is only {} bytes", many.len());
        assert_eq!(
            super::bare_separated_byte_count(many.as_bytes(), &[], true),
            46_500,
            "20 lines of 31-character bare groups charged the wrong total"
        );
        assert!(
            !check("notes.txt", many.as_bytes()).is_empty(),
            "20 lines of 31-character bare groups passed"
        );
    }

    // FINDING (2026-12-11 r17 round 2). The bare sub-32 run reset at every
    // newline, so 45 lines of one 31-character group (1,035 bytes) charged
    // zero in a .txt and in a `//` comment; the run now spans lines.
    #[test]
    fn bare_single_sub32_groups_accumulate() {
        let alphabet = b64_alphabet();
        let mut group: Vec<u8> = (0..31)
            .map(|i| alphabet[(i * 5) % alphabet.len()])
            .collect();
        group[0] = b'A';
        group[1] = b'0';
        group[2] = b'z';
        let group = String::from_utf8(group).unwrap();
        let txt = format!(
            "{}\n",
            (0..45).map(|_| group.as_str()).collect::<Vec<_>>().join("\n")
        );
        assert_eq!(
            super::bare_separated_byte_count(txt.as_bytes(), &[], true),
            1_046,
            "45 single-group lines charged the wrong total"
        );
        assert!(
            !check("notes.txt", txt.as_bytes()).is_empty(),
            "45 single-group lines in a .txt passed"
        );
        let comment = format!(
            "{}\n",
            (0..45)
                .map(|_| format!("// {group}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert_eq!(
            super::bare_separated_byte_count(comment.as_bytes(), &[], false),
            1_046,
            "45 single-group comment lines charged the wrong total"
        );
        assert!(
            !check("src/note.rs", comment.as_bytes()).is_empty(),
            "45 single-group `//` lines passed"
        );
    }

    // FINDING (2026-12-11 r17 round 4). The dump-scale label rule accepted a
    // 63-letter chunk as a "label" and charged only the trailing hex run, so
    // 1,000 chunks ahead of an eight-byte run (64 KB, 47,000 bytes decoded)
    // charged zero, and 128 single-chunk lines with an eight-byte run hid
    // 6,016 bytes. A payload-scale letter chunk before the run is charged as a
    // letter chunk whether or not the run is read as a dump.
    #[test]
    fn dump_run_does_not_erase_prefix_chunks() {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        let chunks: Vec<String> = (0..1_000)
            .map(|n| {
                (0..63)
                    .map(|i| alphabet[(n * 5 + i) % alphabet.len()] as char)
                    .collect()
            })
            .collect();
        let joined = chunks.join(" ");
        let line = format!("const D: &str = \"{joined} a1 b1 c1 d1 e1 f1 11 22\";\n");
        assert!(line.len() > 64_000, "fixture is only {} bytes", line.len());
        let (hex, base64) = quoted_short_byte_count(line.as_bytes());
        assert_eq!(hex, 8, "the eight-byte run was charged the wrong total");
        assert_eq!(base64, 47_000, "a dump-scale run erased 1,000 letter chunks");
        assert!(
            !check("src/data.rs", line.as_bytes()).is_empty(),
            "1,000 letter chunks ahead of an eight-byte run passed"
        );
        // The control ends with `a1 b1`: the separated reader already charges
        // the chunks, so the same total stands.
        let control = format!("const D: &str = \"{joined} a1 b1\";\n");
        let (_, control_base64) = quoted_short_byte_count(control.as_bytes());
        assert_eq!(
            control_base64, 47_000,
            "the chunk-only control charged the wrong total"
        );
        // One chunk per line stays payload too: 128 lines with an eight-byte
        // run (1,024 hex bytes exactly, so the base64 total is what refuses
        // them) and 64 lines with a 16-byte row.
        let mut many = String::new();
        for n in 0..128 {
            many.push_str(&format!(
                "let s{n} = \"{} 4d 5a 90 00 03 22 41 42\";\n",
                chunks[n]
            ));
        }
        assert_eq!(
            quoted_short_byte_count(many.as_bytes()).1,
            6_016,
            "128 single-chunk dump lines charged the wrong total"
        );
        assert!(
            !check("src/data.rs", many.as_bytes()).is_empty(),
            "128 single-chunk dump lines passed"
        );
        let mut rows = String::new();
        for n in 0..64 {
            rows.push_str(&format!(
                "let s{n} = \"{} 4d 5a 90 00 03 22 41 42 43 44 45 22 46 47 48 49\";\n",
                chunks[n]
            ));
        }
        assert_eq!(
            quoted_short_byte_count(rows.as_bytes()).1,
            3_008,
            "64 single-chunk 16-byte rows charged the wrong total"
        );
        assert!(
            !check("src/data.rs", rows.as_bytes()).is_empty(),
            "64 single-chunk 16-byte rows passed"
        );
    }

    // FINDING (2026-12-11 r17 rounds 5-7). A long all-letter chunk is a
    // payload chunk whatever token follows it on the literal line. Behind
    // `a1 b1 11 22` it is charged by neither reader (the four-byte run is too
    // short for the dump reader, and two short failures reset the separated
    // reader); behind `foo`, `zz`, `!`, `abcdef abcdef`, `alone`, `12`, or
    // nothing at all, both readers reject the line, so any short decoy freed
    // 6,016 bytes over 128 lines. Attached punctuation (`<chunk>!`,
    // `<chunk>.`, `<chunk>=`) is stripped at the token's edge, and a decoy
    // word list long enough to push the strict gap past 32 is bridged by the
    // identifier-padding pass because the line is payload-like: digits and
    // `_` alone are filler, and only real code punctuation in a token's core
    // (`register(t0)`, `piece's`) marks a source line (2026-12-11 r17 round
    // 7b).
    #[test]
    fn short_failures_do_not_free_a_long_letter_chunk() {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        let lines = |len: usize, suffix: &str| -> String {
            let mut src = String::new();
            for n in 0..128 {
                let chunk: String = (0..len)
                    .map(|i| alphabet[(n * 5 + i) % alphabet.len()] as char)
                    .collect();
                if suffix.is_empty() {
                    src.push_str(&format!("const F{n}: &str = \"{chunk}\";\n"));
                } else {
                    src.push_str(&format!("const F{n}: &str = \"{chunk} {suffix}\";\n"));
                }
            }
            src
        };
        // 63 letters: 47 bytes per chunk, 6,016 over 128 lines; 13 letters is
        // one above the floor: 9 bytes per chunk, 1,152 in all. The `a1 b1`
        // control is the shape the separated reader already read; it charges
        // two hex bytes a line beside the chunks.
        for (len, expected) in [(63, (0, 6_016)), (13, (0, 1_152))] {
            for suffix in [
                "",
                "foo",
                "zz",
                "!",
                "abcdef abcdef",
                "alone",
                "12",
                "a1 b1 11 22",
            ] {
                let src = lines(len, suffix);
                assert_eq!(
                    quoted_short_byte_count(src.as_bytes()),
                    expected,
                    "{len}-letter chunks with {suffix:?} after them were charged the wrong total"
                );
                assert!(
                    !check("src/data.rs", src.as_bytes()).is_empty(),
                    "{len}-letter chunks with {suffix:?} after them passed"
                );
            }
            let control = lines(len, "a1 b1");
            assert_eq!(
                quoted_short_byte_count(control.as_bytes()),
                (256, expected.1),
                "the {len}-letter `a1 b1` control charged the wrong total"
            );
            assert!(
                !check("src/data.rs", control.as_bytes()).is_empty(),
                "the {len}-letter `a1 b1` control passed"
            );
        }
        // FINDING 1 (2026-12-11 r17 round 7). Punctuation attached to the
        // chunk must not hide it: the token scan strips edge punctuation the
        // way the separated reader does, so `<chunk>!`, `<chunk>.` and
        // `<chunk>=` are chunks. The fixed-width index keeps the inter-line
        // gap constant, as the reviewer measured it.
        let indexed = |len: usize, tail: &str| -> String {
            let mut src = String::new();
            for n in 0..128 {
                let chunk: String = (0..len)
                    .map(|i| alphabet[(n * 5 + i) % alphabet.len()] as char)
                    .collect();
                src.push_str(&format!("const A{n:03}: &str = \"{chunk}{tail}\";\n"));
            }
            src
        };
        for (len, expected) in [(63, (0, 6_016)), (13, (0, 1_152))] {
            for tail in ["!", "! foo", ".", "= foo", "=", "! a1"] {
                let src = indexed(len, tail);
                // `a1` is itself a two-character hex group: one hex byte a
                // line behind the chunk.
                let expected_tail = if tail == "! a1" {
                    (128, expected.1)
                } else {
                    expected
                };
                assert_eq!(
                    quoted_short_byte_count(src.as_bytes()),
                    expected_tail,
                    "{len}-letter chunks with {tail:?} attached were charged the wrong total"
                );
                assert!(
                    !check("src/data.rs", src.as_bytes()).is_empty(),
                    "{len}-letter chunks with {tail:?} attached passed"
                );
            }
            // FINDING 2 (2026-12-11 r17 round 7). A decoy word list pushes
            // the strict gap past 32 (15 letters make it 33 with this index);
            // a payload line's words are padding in the identifier pass, so
            // the chunk is still grouped. Each suffix word stays short of the
            // payload floor, so only the chunks are charged.
            for letters in 12..=17 {
                let tail = format!(
                    " abcdef abcdef{}",
                    ["", " a", " ab", " abc", " abcd", " abcde"][letters - 12]
                );
                let src = indexed(len, &tail);
                assert_eq!(
                    quoted_short_byte_count(src.as_bytes()),
                    expected,
                    "{len}-letter chunks with a {letters}-letter decoy were charged the wrong total"
                );
                assert!(
                    !check("src/data.rs", src.as_bytes()).is_empty(),
                    "{len}-letter chunks with a {letters}-letter decoy passed"
                );
            }
            // Round 7b: the long word pad behind an attached tail (candidate
            // 1) or a short non-word decoy (candidate 2). `payload_like` is
            // real code punctuation inside a token's core, not a digit or `_`
            // on the raw token, so `<chunk>!`, `9`, `_a`, `_name` and `zz9`
            // no longer break the line flag and the identifier pass bridges
            // the 35-byte strict gap.
            for tail in ["", "!", ".", "="] {
                let src = indexed(len, &format!("{tail} abcdef abcdef abc"));
                assert_eq!(
                    quoted_short_byte_count(src.as_bytes()),
                    expected,
                    "{len}-letter chunks with {tail:?} and a long pad were charged the wrong total"
                );
                assert!(
                    !check("src/data.rs", src.as_bytes()).is_empty(),
                    "{len}-letter chunks with {tail:?} and a long pad passed"
                );
            }
            for decoy in ["", "foo", "zz", "!", "9", "_a", "_name", "zz9", "abcdef abcdef"] {
                let body = if decoy.is_empty() {
                    String::new()
                } else {
                    format!(" {decoy}")
                };
                let src = indexed(len, &body);
                // `zz9` is the one exception, and it charges more: a
                // qualifying separated group is read by that reader as well,
                // so its two base64 bytes a line add 256 to the chunk total.
                let want = if decoy == "zz9" {
                    (0, expected.1 + 256)
                } else {
                    expected
                };
                assert_eq!(
                    quoted_short_byte_count(src.as_bytes()),
                    want,
                    "{len}-letter chunks with the decoy {decoy:?} were charged the wrong total"
                );
                assert!(
                    !check("src/data.rs", src.as_bytes()).is_empty(),
                    "{len}-letter chunks with the decoy {decoy:?} passed"
                );
                if decoy.is_empty() {
                    continue;
                }
                let src = indexed(len, &format!(" {decoy} abcdef abcdef abc"));
                assert_eq!(
                    quoted_short_byte_count(src.as_bytes()),
                    expected,
                    "{len}-letter chunks with the decoy {decoy:?} and a long pad were charged the wrong total"
                );
                assert!(
                    !check("src/data.rs", src.as_bytes()).is_empty(),
                    "{len}-letter chunks with the decoy {decoy:?} and a long pad passed"
                );
            }
        }
        // The host.rs-like shape: one literal holding shader declarations
        // around `//` comment text (the block at host.rs:4746-4755). A
        // scanned chunk whose line carries no hex token is read with the
        // strict 32-byte code gap only; letting identifier text pad that gap
        // as well would charge the four shader type names as if the literal
        // were a split payload (28 bytes here, 68 with the flag forced;
        // measured 2026-12-11 r17 rounds 6-7).
        let shader = "const SHADER: &str = \"\n    uint cap_base;\n    uint cap_limit;\n};\nByteAddressBuffer now : register(t0);\n// 16 bytes per piece of the copy: the hash of its bytes when they were\n// last sent up (or hashed whole, the first time).\nRWByteAddressBuffer hashes : register(u0);\nRWByteAddressBuffer differs : register(u1);\n// With 4: beside each piece's dword of `differs`, the slot of `capture` it went to, plus one (0: none);\n// past the results, the plans' counters.\nRWByteAddressBuffer slots : register(u2);\n// With 4: the pieces found differing, a slot each, from where the compare hashes them.\nRWByteAddressBuffer capture : register(u3);\n\";\n";
        assert_eq!(
            quoted_short_byte_count(shader.as_bytes()),
            (0, 28),
            "the HLSL declaration block was charged as a split payload"
        );
        assert!(check("src/shader.rs", shader.as_bytes()).is_empty());
    }

    // FINDING 4 (2026-12-11 r14 round). bare_dump_bytes scanned every literal
    // for every line: quadratic. With that scan restored, the 2 MiB fixture
    // below took 46.4 s; the masked reader runs it in 0.58 s (measured
    // 2026-12-11 r15). Quadratic growth would hang the pre-commit hook and
    // CI, so the reader masks the literals once instead.
    #[test]
    fn bare_dump_scanning_is_linear() {
        let mut content = String::new();
        while content.len() < 2 * 1024 * 1024 {
            content.push_str("let s = \"x\";\n");
        }
        let started = std::time::Instant::now();
        let _ = check("src/lines.rs", content.as_bytes());
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(15),
            "2 MiB of one literal per line took {elapsed:?} (quadratic literal scan?)"
        );
    }

    /// Reproduces the reviewer's table: one literal per line, 16 hex groups
    /// beside it. Run it before and after a change to the bare-dump reader:
    /// `cargo test -p xtask measure_bare_dump_timing -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn measure_bare_dump_timing() {
        let line = "let s = \"x\"; 4d 5a 90 03 22 41 42 43 44 45 22 46 47 48 49\n";
        for kib in [16usize, 32, 64, 128, 256, 512, 1024, 2048, 4096] {
            let mut content = String::new();
            while content.len() < kib * 1024 {
                content.push_str(line);
            }
            let started = std::time::Instant::now();
            let _ = check("src/lines.rs", content.as_bytes());
            println!("{kib} KiB: {:?}", started.elapsed());
        }
    }
}

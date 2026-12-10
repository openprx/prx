//! Quote-aware POSIX shell line-continuation folding, segment splitting, and risk catalogues.

pub(in crate::security) const HIGH_RISK_BINARIES: &[&str] = &[
    "rm",
    "mkfs",
    "dd",
    "shutdown",
    "reboot",
    "halt",
    "poweroff",
    "sudo",
    "su",
    "chown",
    "chmod",
    "useradd",
    "userdel",
    "usermod",
    "passwd",
    "mount",
    "umount",
    "iptables",
    "ufw",
    "firewall-cmd",
    "curl",
    "wget",
    "nc",
    "ncat",
    "netcat",
    "scp",
    "ssh",
    "ftp",
    "telnet",
];

pub(in crate::security) const DESTRUCTIVE_PATTERNS: &[&str] = &["rm -rf /", "rm -fr /", ":(){:|:&};:"];

pub(in crate::security) const GIT_WRITE_SUBCOMMANDS: &[&str] = &[
    "commit",
    "push",
    "reset",
    "clean",
    "rebase",
    "merge",
    "cherry-pick",
    "revert",
    "branch",
    "checkout",
    "switch",
    "tag",
];

pub(in crate::security) const JS_PKG_MANAGERS: &[&str] = &["npm", "pnpm", "yarn"];
pub(in crate::security) const JS_PKG_WRITE_VERBS: &[&str] =
    &["install", "add", "remove", "uninstall", "update", "publish"];
pub(in crate::security) const CARGO_WRITE_VERBS: &[&str] = &["add", "remove", "install", "clean", "publish"];
pub(in crate::security) const FS_MUTATION_BINARIES: &[&str] = &["touch", "mkdir", "mv", "cp", "ln"];

/// Lexer quote mode tracked while scanning shell command text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::security) enum QuoteState {
    None,
    Single,
    Double,
}

/// Strip leading `KEY=VALUE` environment bindings from a shell command segment.
pub(in crate::security) fn strip_leading_env_vars(segment: &str) -> &str {
    let mut remainder = segment.trim_start();
    while let Some(token) = remainder.split_whitespace().next() {
        let starts_like_ident = token
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_');
        if starts_like_ident && token.contains('=') {
            remainder = remainder.strip_prefix(token).unwrap_or("").trim_start();
        } else {
            break;
        }
    }
    remainder
}

/// Collapse POSIX `\<LF>` and `\<CRLF>` continuations outside single quotes,
/// respecting odd vs. even runs of preceding backslashes.
pub(in crate::security) fn fold_shell_line_continuations(raw: &str) -> String {
    let scalars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut mode = QuoteState::None;
    let mut pos = 0;

    while let Some(&ch) = scalars.get(pos) {
        if mode == QuoteState::Single {
            out.push(ch);
            if ch == '\'' {
                mode = QuoteState::None;
            }
            pos += 1;
            continue;
        }

        if ch == '\\' {
            let start = pos;
            while scalars.get(pos) == Some(&'\\') {
                pos += 1;
            }
            let slash_count = pos - start;
            let newline_width = match scalars.get(pos..) {
                Some(['\r', '\n', ..]) => 2,
                Some(['\n', ..]) => 1,
                _ => 0,
            };

            if newline_width > 0 && slash_count % 2 == 1 {
                out.extend(std::iter::repeat_n('\\', slash_count - 1));
                pos += newline_width;
                continue;
            }

            out.extend(std::iter::repeat_n('\\', slash_count));
            if slash_count % 2 == 1
                && let Some(&next_ch) = scalars.get(pos)
            {
                out.push(next_ch);
                pos += 1;
            }
            continue;
        }

        out.push(ch);
        mode = match (mode, ch) {
            (QuoteState::None, '\'') => QuoteState::Single,
            (QuoteState::None, '"') => QuoteState::Double,
            (QuoteState::Double, '"') => QuoteState::None,
            (current, _) => current,
        };
        pos += 1;
    }

    out
}

/// Partition a shell command into trimmed sub-commands separated by unquoted `;`, `\n`, `|`, `||`, or `&&`.
pub(in crate::security) fn split_unquoted_segments(command: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut buf = String::new();
    let mut mode = QuoteState::None;
    let mut pending_escape = false;
    let mut iter = command.chars().peekable();

    let flush_part = |acc: &mut Vec<String>, current: &mut String| {
        let clean = current.trim();
        if !clean.is_empty() {
            acc.push(clean.to_owned());
        }
        current.clear();
    };

    while let Some(ch) = iter.next() {
        match mode {
            QuoteState::Single => {
                if ch == '\'' {
                    mode = QuoteState::None;
                }
                buf.push(ch);
            }
            QuoteState::Double => {
                if pending_escape {
                    pending_escape = false;
                } else if ch == '\\' {
                    pending_escape = true;
                } else if ch == '"' {
                    mode = QuoteState::None;
                }
                buf.push(ch);
            }
            QuoteState::None => {
                if pending_escape {
                    pending_escape = false;
                    buf.push(ch);
                    continue;
                }
                if ch == '\\' {
                    pending_escape = true;
                    buf.push(ch);
                    continue;
                }
                match ch {
                    '\'' => {
                        mode = QuoteState::Single;
                        buf.push(ch);
                    }
                    '"' => {
                        mode = QuoteState::Double;
                        buf.push(ch);
                    }
                    ';' | '\n' => flush_part(&mut parts, &mut buf),
                    '|' => {
                        let _ = iter.next_if_eq(&'|');
                        flush_part(&mut parts, &mut buf);
                    }
                    '&' => {
                        if iter.next_if_eq(&'&').is_some() {
                            flush_part(&mut parts, &mut buf);
                        } else {
                            buf.push(ch);
                        }
                    }
                    other => buf.push(other),
                }
            }
        }
    }

    flush_part(&mut parts, &mut buf);
    parts
}

/// Return `true` if `command` contains a standalone unquoted `&` background operator (excluding `&&`).
pub(in crate::security) fn has_standalone_background_amp(command: &str) -> bool {
    let mut mode = QuoteState::None;
    let mut pending_escape = false;
    let mut iter = command.chars().peekable();

    while let Some(ch) = iter.next() {
        match mode {
            QuoteState::Single => {
                if ch == '\'' {
                    mode = QuoteState::None;
                }
            }
            QuoteState::Double => {
                if pending_escape {
                    pending_escape = false;
                } else if ch == '\\' {
                    pending_escape = true;
                } else if ch == '"' {
                    mode = QuoteState::None;
                }
            }
            QuoteState::None => {
                if pending_escape {
                    pending_escape = false;
                } else if ch == '\\' {
                    pending_escape = true;
                } else {
                    match ch {
                        '\'' => mode = QuoteState::Single,
                        '"' => mode = QuoteState::Double,
                        '&' if iter.next_if_eq(&'&').is_none() => return true,
                        _ => {}
                    }
                }
            }
        }
    }
    false
}

/// Return `true` if `needle` appears outside single/double quotes without backslash escaping.
pub(in crate::security) fn has_unquoted_char(command: &str, needle: char) -> bool {
    let mut mode = QuoteState::None;
    let mut pending_escape = false;

    for ch in command.chars() {
        match mode {
            QuoteState::Single => {
                if ch == '\'' {
                    mode = QuoteState::None;
                }
            }
            QuoteState::Double => {
                if pending_escape {
                    pending_escape = false;
                } else if ch == '\\' {
                    pending_escape = true;
                } else if ch == '"' {
                    mode = QuoteState::None;
                }
            }
            QuoteState::None => {
                if pending_escape {
                    pending_escape = false;
                } else if ch == '\\' {
                    pending_escape = true;
                } else if ch == '\'' {
                    mode = QuoteState::Single;
                } else if ch == '"' {
                    mode = QuoteState::Double;
                } else if ch == needle {
                    return true;
                }
            }
        }
    }
    false
}

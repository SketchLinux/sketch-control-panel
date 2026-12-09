//! Edits `hosts/<host>/panel.nix` in the user's configuration repository: the
//! NixOS settings the panel changes for the user. The writer changes only the
//! lines it manages and keeps everything else in the file as it is.

/// A new `panel.nix`, before any setting is in it.
const TEMPLATE: &str = "# Settings changed from the Sketch Control Panel. You can edit this file;
# the panel changes only the lines that it manages.
{
}
";

/// The value of `option = true|false;` in `text`, if a line sets it.
pub fn get_bool(text: &str, option: &str) -> Option<bool> {
    code_lines(text).find_map(|(_, line)| assignment(line, option).map(|a| a.value))
}

/// Sets `option = value;` in a Nix module, keeping the other settings.
///
/// Fails, rather than guess, when the option is set in a form the panel does
/// not write itself (for example nested in an attribute set, or with `mkForce`).
pub fn set_bool(text: &str, option: &str, value: bool) -> Result<String, String> {
    let text = if text.trim().is_empty() {
        TEMPLATE
    } else {
        text
    };
    let leaf = option.rsplit('.').next().unwrap_or(option);
    let mut found = None;
    for (start, line) in code_lines(text) {
        if let Some(a) = assignment(line, option) {
            if found.is_some() {
                return Err(format!("{option} is set more than once; remove one line."));
            }
            found = Some((start + a.value_at, a.value_len));
        } else if code_part(line).contains(leaf) {
            return Err(format!(
                "{option} is set in a form the panel cannot change; edit the file by hand."
            ));
        }
    }
    let v = if value { "true" } else { "false" };
    if let Some((at, len)) = found {
        let mut out = String::with_capacity(text.len());
        out.push_str(&text[..at]);
        out.push_str(v);
        out.push_str(&text[at + len..]);
        return Ok(out);
    }
    let close = last_close_brace(text)
        .ok_or_else(|| "the file is not a Nix attribute set ({ … }).".to_owned())?;
    let line_start = text[..close].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let mut out = String::with_capacity(text.len() + 48);
    if text[line_start..close].trim().is_empty() {
        out.push_str(&text[..line_start]);
        out.push_str(&format!("  {option} = {v};\n"));
        out.push_str(&text[line_start..]);
    } else {
        out.push_str(text[..close].trim_end());
        out.push_str(&format!(" {option} = {v}; "));
        out.push_str(&text[close..]);
    }
    Ok(out)
}

struct Assignment {
    value: bool,
    /// Byte offset and length of `true`/`false` within the line.
    value_at: usize,
    value_len: usize,
}

/// Recognises `option = true;` or `option = false;`, with an optional comment after it.
fn assignment(line: &str, option: &str) -> Option<Assignment> {
    let rest = line.trim_start().strip_prefix(option)?;
    let after_eq = rest.trim_start().strip_prefix('=')?;
    let value_at = line.len() - after_eq.trim_start().len();
    let after_eq = after_eq.trim_start();
    let (value, value_len) = if after_eq.starts_with("true") {
        (true, 4)
    } else if after_eq.starts_with("false") {
        (false, 5)
    } else {
        return None;
    };
    let tail = after_eq[value_len..].trim_start();
    if !tail.starts_with(';') || !code_part(&tail[1..]).trim().is_empty() {
        return None;
    }
    Some(Assignment {
        value,
        value_at,
        value_len,
    })
}

/// The part of a line before a `#` comment.
fn code_part(line: &str) -> &str {
    line.split('#').next().unwrap_or("")
}

/// Lines with their byte offsets, without lines that are only a comment.
fn code_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut start = 0;
    text.split_inclusive('\n').filter_map(move |raw| {
        let at = start;
        start += raw.len();
        let line = raw.trim_end_matches(['\n', '\r']);
        (!line.trim_start().starts_with('#')).then_some((at, line))
    })
}

/// Byte offset of the last `}` that is code, not inside a comment or a string.
fn last_close_brace(text: &str) -> Option<usize> {
    let b = text.as_bytes();
    let mut last = None;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'\'' if b.get(i + 1) == Some(&b'\'') => {
                i += 2;
                while i + 1 < b.len() {
                    if b[i] == b'\'' && b[i + 1] == b'\'' {
                        // '''  ''$  ''\ are escapes inside an indented string.
                        if matches!(b.get(i + 2), Some(b'\'' | b'$' | b'\\')) {
                            i += 3;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'}' => last = Some(i),
            _ => {}
        }
        i += 1;
    }
    last
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPT: &str = "sketch.vpn.killSwitch";

    /// Checks the text with `nix-instantiate --parse` where Nix is installed.
    fn assert_parses(text: &str) {
        let dir = std::env::temp_dir().join(format!("sketch-hostnix-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join(format!("{}.nix", text.len()));
        if std::fs::write(&file, text).is_err() {
            return;
        }
        let out = std::process::Command::new("nix-instantiate")
            .arg("--parse")
            .arg(&file)
            .output();
        let _ = std::fs::remove_file(&file);
        match out {
            Ok(o) => assert!(
                o.status.success(),
                "not valid Nix:\n{text}\n{}",
                String::from_utf8_lossy(&o.stderr)
            ),
            Err(_) => eprintln!("nix-instantiate not found; syntax not checked"),
        }
    }

    #[test]
    fn creates_a_new_file() {
        let out = set_bool("", OPT, true).unwrap_or_default();
        assert!(out.contains("  sketch.vpn.killSwitch = true;\n}"), "{out}");
        assert_eq!(get_bool(&out, OPT), Some(true));
        assert_parses(&out);
    }

    #[test]
    fn changes_the_value_in_place_and_keeps_the_rest() {
        let text = "{ pkgs, ... }:\n{\n  # kill switch below\n  services.foo.enable = true;\n  sketch.vpn.killSwitch = true; # chosen at install\n  environment.etc.\"x\".text = ''\n    } not code\n  '';\n}\n";
        let out = set_bool(text, OPT, false).unwrap_or_default();
        assert_eq!(
            out,
            text.replace("killSwitch = true;", "killSwitch = false;")
        );
        assert_eq!(get_bool(&out, OPT), Some(false));
        assert_parses(&out);
    }

    #[test]
    fn adds_the_line_before_the_closing_brace() {
        let text = "{ ... }:\n{\n  services.foo.enable = true;\n  # sketch.vpn.killSwitch = true;\n  x = \"}\";\n} # end\n";
        let out = set_bool(text, OPT, true).unwrap_or_default();
        assert_eq!(
            out,
            "{ ... }:\n{\n  services.foo.enable = true;\n  # sketch.vpn.killSwitch = true;\n  x = \"}\";\n  sketch.vpn.killSwitch = true;\n} # end\n"
        );
        assert_parses(&out);
    }

    #[test]
    fn adds_to_a_one_line_set() {
        let out = set_bool("{ a = 1; }", OPT, false).unwrap_or_default();
        assert_eq!(out, "{ a = 1; sketch.vpn.killSwitch = false; }");
        assert_parses(&out);
    }

    #[test]
    fn refuses_forms_it_does_not_write() {
        assert!(set_bool("{ sketch.vpn = { killSwitch = true; }; }", OPT, false).is_err());
        assert!(set_bool("{ sketch.vpn.killSwitch = lib.mkForce true; }", OPT, false).is_err());
        assert!(
            set_bool(
                "{\n  sketch.vpn.killSwitch = true;\n  sketch.vpn.killSwitch = false;\n}",
                OPT,
                true
            )
            .is_err()
        );
        assert!(set_bool("# only a comment\n", OPT, true).is_err());
    }
}

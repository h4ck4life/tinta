//! Git conflict markers: finding the blocks in a file and settling them.

/// Settles every conflict block with `ours`, `theirs` or `both`. Returns `None` when the text has
/// no markers, and an error when they are malformed, so a half-edited file is never mangled.
pub fn resolve(text: &str, choice: &str) -> Result<Option<String>, String> {
    #[derive(PartialEq)]
    enum At {
        Outside,
        Ours,
        Base,
        Theirs,
    }
    let mut out = String::with_capacity(text.len());
    let (mut at, mut width, mut found) = (At::Outside, 0, false);
    for (index, line) in text.split_inclusive('\n').enumerate() {
        let content = line.trim_end_matches(['\n', '\r']);
        let first = content.chars().next().unwrap_or(' ');
        let run = content.chars().take_while(|c| *c == first).count();
        let is_marker = matches!(first, '<' | '|' | '=' | '>')
            && run >= 7
            && content[run..].chars().next().is_none_or(char::is_whitespace)
            && !(first == '=' && !content[run..].trim().is_empty());
        // A lone `=======` or `|||||||` outside a conflict is ordinary text, such as a heading.
        if !is_marker || (at == At::Outside && matches!(first, '=' | '|')) || (at != At::Outside && run != width) {
            let keep = match at {
                At::Outside => true,
                At::Ours => choice != "theirs",
                At::Base => false,
                At::Theirs => choice != "ours",
            };
            if keep {
                out.push_str(line);
            }
            continue;
        }
        at = match (at, first) {
            (At::Outside, '<') => {
                (width, found) = (run, true);
                At::Ours
            }
            (At::Ours, '|') => At::Base,
            (At::Ours | At::Base, '=') => At::Theirs,
            (At::Theirs, '>') => At::Outside,
            _ => return Err(format!("The conflict marker on line {} is out of place. Fix the conflict in the editor instead.", index + 1)),
        };
    }
    if at != At::Outside {
        return Err("A conflict in this file has no end marker. Fix it in the editor instead.".into());
    }
    Ok(found.then_some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settles_blocks_and_rejects_malformed_ones() {
        let text = "Title\n=======\r\n<<<<<<< HEAD\na\n||||||| base\nold\n=======\nb\n>>>>>>> x\nend";
        let settle = |choice| resolve(text, choice).unwrap().unwrap();
        assert_eq!(settle("ours"), "Title\n=======\r\na\nend");
        assert_eq!(settle("theirs"), "Title\n=======\r\nb\nend");
        assert_eq!(settle("both"), "Title\n=======\r\na\nb\nend");
        assert_eq!(resolve("plain\n=======\n", "ours").unwrap(), None);
        assert!(resolve("<<<<<<< a\nx\n", "ours").is_err());
        assert!(resolve("<<<<<<< a\nx\n>>>>>>> b\n", "ours").is_err());
    }
}

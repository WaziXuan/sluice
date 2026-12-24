//! Tricks with file names that every place has to know: characters nobody can see.

/// The longest run of blanks a name keeps.
const MOST_BLANKS: usize = 3;

/// Characters without a shape of their own. The direction marks can show `x\u{202e}fdp.exe`
/// as `xexe.pdf`. U+200C and U+200D stay allowed: Persian, Indic scripts and emoji need them.
pub fn hidden_mark(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200B}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// The name without hidden marks, and without long runs of blanks, which push the real
/// ending out of view.
pub fn without_tricks(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut blanks = String::new();
    for c in name.chars().filter(|&c| !hidden_mark(c)) {
        if c.is_whitespace() {
            blanks.push(c);
            continue;
        }
        end_run(&mut out, &mut blanks);
        out.push(c);
    }
    end_run(&mut out, &mut blanks);
    out
}

fn end_run(out: &mut String, blanks: &mut String) {
    if blanks.chars().count() > MOST_BLANKS {
        out.push(' ');
    } else {
        out.push_str(blanks);
    }
    blanks.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_marks_and_long_gaps_go() {
        for (name, want) in [
            ("invoice\u{202E}fdp.exe", "invoicefdp.exe"),
            ("\u{FEFF}a\u{200B}b\u{2066}c\u{2069}.txt", "abc.txt"),
            ("report.pdf                         .exe", "report.pdf .exe"),
            ("a\u{3000}\u{3000}\u{3000}\u{3000}\u{3000}b", "a b"),
            ("two  blanks.txt", "two  blanks.txt"),
            ("می\u{200C}خواهم.txt", "می\u{200C}خواهم.txt"),
            ("👩\u{200D}💻.txt", "👩\u{200D}💻.txt"),
        ] {
            assert_eq!(without_tricks(name), want);
        }
    }
}

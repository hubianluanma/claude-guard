use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// Bidirectional map between local word list and placeholders. Words never leave this machine.
pub struct WordGuard {
    words: Vec<String>,
    maskers: Vec<Masker>,
}

struct Masker {
    word: String,
    index: usize,
    ignore_case: bool,
    boundary: bool,
}

impl WordGuard {
    pub fn from_file(
        path: &Path,
        case_sensitive: bool,
        word_boundary: bool,
    ) -> Result<Self, String> {
        let text = fs::read_to_string(path)
            .map_err(|err| format!("failed to read word list {}: {err}", path.display()))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let words = load_words(text);
        if words.is_empty() {
            return Err(format!("sensitive word list is empty: {}", path.display()));
        }
        Ok(Self::new(words, !case_sensitive, word_boundary))
    }

    pub fn new(mut words: Vec<String>, ignore_case: bool, word_boundary: bool) -> Self {
        words.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));
        let maskers = words
            .iter()
            .enumerate()
            .map(|(index, word)| Masker {
                boundary: word_boundary && ascii_word_token(word),
                ignore_case,
                index,
                word: word.clone(),
            })
            .collect();
        Self { words, maskers }
    }

    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn mask(&self, text: &str) -> String {
        let mut text = text.to_string();
        for masker in &self.maskers {
            text = replace_word(
                &text,
                &masker.word,
                &placeholder(masker.index),
                masker.ignore_case,
                masker.boundary,
            );
        }
        text
    }

    pub fn unmask(&self, text: &str) -> String {
        if !text.contains('⟦') {
            return text.to_string();
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find('⟦') {
            out.push_str(&rest[..start]);
            let tail = &rest[start..];
            if let Some((len, word)) = self.match_placeholder(tail) {
                out.push_str(word);
                rest = &tail[len..];
            } else {
                let ch = tail.chars().next().unwrap();
                out.push(ch);
                rest = &tail[ch.len_utf8()..];
            }
        }
        out.push_str(rest);
        out
    }

    pub fn contains_placeholder(&self, text: &str) -> bool {
        if !text.contains('⟦') {
            return false;
        }
        self.words
            .iter()
            .enumerate()
            .any(|(index, _)| text.contains(&placeholder(index)))
    }

    fn match_placeholder<'a>(&'a self, text: &'a str) -> Option<(usize, &'a str)> {
        let after_mark = text.strip_prefix("⟦SG")?;
        let digits = after_mark
            .char_indices()
            .take_while(|(_, ch)| ch.is_ascii_digit())
            .last()
            .map(|(idx, ch)| idx + ch.len_utf8())?;
        if digits == 0 {
            return None;
        }
        let (num, after_num) = after_mark.split_at(digits);
        let after = after_num.strip_prefix('⟧')?;
        let index: usize = num.parse().ok()?;
        let word = self.words.get(index)?;
        Some((text.len() - after.len(), word))
    }
}

pub fn load_words(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut words = Vec::new();
    for line in text.lines() {
        let word = line.trim();
        if word.is_empty() || word.starts_with('#') {
            continue;
        }
        if seen.insert(word.to_string()) {
            words.push(word.to_string());
        }
    }
    // Longest first; same length keeps file order so short words do not cut longer ones.
    words.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));
    words
}

fn placeholder(index: usize) -> String {
    format!("⟦SG{index}⟧")
}

fn ascii_word_token(word: &str) -> bool {
    let mut has_alnum = false;
    for ch in word.chars() {
        if ch.is_ascii_alphanumeric() {
            has_alnum = true;
        } else if ch != '_' {
            return false;
        }
    }
    has_alnum
}

fn replace_word(text: &str, word: &str, repl: &str, ignore_case: bool, boundary: bool) -> String {
    if word.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let left_ok = !boundary || left_boundary(text, i);
        if left_ok {
            if let Some(len) = eq_at(text, i, word, ignore_case) {
                if !boundary || right_boundary(text, i + len) {
                    out.push_str(repl);
                    i += len;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn left_boundary(text: &str, i: usize) -> bool {
    if i == 0 {
        return true;
    }
    match text[..i].chars().next_back() {
        Some(ch) => !is_ascii_word_char(ch),
        None => true,
    }
}

fn right_boundary(text: &str, i: usize) -> bool {
    if i >= text.len() {
        return true;
    }
    match text[i..].chars().next() {
        Some(ch) => !is_ascii_word_char(ch),
        None => true,
    }
}

fn is_ascii_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

fn eq_at(text: &str, i: usize, word: &str, ignore_case: bool) -> Option<usize> {
    if word.is_ascii() {
        let end = i + word.len();
        let slice = text.get(i..end)?;
        let matched = if ignore_case {
            slice.eq_ignore_ascii_case(word)
        } else {
            slice == word
        };
        return matched.then_some(word.len());
    }

    let mut nbytes = 0;
    let mut chars = text[i..].chars();
    for expected in word.chars() {
        let got = chars.next()?;
        nbytes += got.len_utf8();
        let same = if ignore_case {
            chars_eq_ignore_case(got, expected)
        } else {
            got == expected
        };
        if !same {
            return None;
        }
    }
    Some(nbytes)
}

fn chars_eq_ignore_case(a: char, b: char) -> bool {
    if a == b || a.eq_ignore_ascii_case(&b) {
        return true;
    }
    let mut left = a.to_lowercase();
    let mut right = b.to_lowercase();
    loop {
        match (left.next(), right.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) if x == y => {}
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> WordGuard {
        // Same words/order as the old Python build: longest first, then appearance order.
        let words = load_words("cat\n敏感词AB\n敏感词A\nCat\n# comment\n\n  \n");
        WordGuard::new(words, true, true)
    }

    #[test]
    fn matches_previous_python_rules() {
        let guard = sample();
        assert_eq!(
            guard.words,
            vec![
                "敏感词AB".to_string(),
                "敏感词A".to_string(),
                "cat".to_string(),
                "Cat".to_string(),
            ]
        );
        assert_eq!(guard.mask("category"), "category");
        assert_eq!(guard.mask("the cat sat"), "the ⟦SG2⟧ sat");
        assert_eq!(guard.mask("于cat……"), "于⟦SG2⟧……");
        assert_eq!(guard.mask("cat_cat"), "cat_cat");
        assert_eq!(guard.mask("foo_cat"), "foo_cat");
        assert_eq!(guard.mask("cat_foo"), "cat_foo");
        assert_eq!(guard.mask("(cat)"), "(⟦SG2⟧)");
        assert_eq!(guard.mask("CAT"), "⟦SG2⟧");
        assert_eq!(guard.mask("敏感词AB和敏感词A"), "⟦SG0⟧和⟦SG1⟧");
        assert_eq!(
            guard.unmask(&guard.mask("于cat……敏感词AB")),
            "于cat……敏感词AB"
        );
    }

    #[test]
    fn punctuation_words_are_substrings() {
        let guard = WordGuard::new(vec!["ab.cd".into(), "XX Tea".into()], true, true);
        assert_eq!(guard.mask("zab.cdz"), "z⟦SG1⟧z");
        assert_eq!(guard.mask("xx teapot"), "⟦SG0⟧pot");
    }

    #[test]
    fn case_sensitive_keeps_different_case() {
        let guard = WordGuard::new(vec!["cat".into()], false, true);
        assert_eq!(guard.mask("CAT"), "CAT");
        assert_eq!(guard.mask("cat"), "⟦SG0⟧");
    }
}

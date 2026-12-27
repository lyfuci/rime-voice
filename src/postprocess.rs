use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacementRule {
    pub wrong: String,
    pub right: String,
    pub is_ascii_word: bool,
}

#[derive(Debug, Clone, Default)]
pub struct HotwordReplacer {
    rules: Vec<ReplacementRule>,
    hints: Vec<String>,
}

impl HotwordReplacer {
    pub fn load_file(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let content = fs::read_to_string(path)
            .map_err(|e| format!("读取热词表失败 ({}): {e}", path.display()))?;
        Ok(Self::parse_tsv(&content))
    }

    pub fn parse_tsv(tsv: &str) -> Self {
        let mut rules = Vec::new();
        let mut hints = Vec::new();

        // Strip UTF-8 BOM prepended by Windows Notepad / Excel / PowerShell.
        let clean_tsv = tsv.strip_prefix('\u{feff}').unwrap_or(tsv);

        for raw_line in clean_tsv.lines() {
            let line = raw_line.trim_start_matches('\u{feff}').trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((left, right)) = line.split_once('\t') {
                let wrong = left.trim();
                let right = right.trim();
                if wrong.is_empty() || right.is_empty() {
                    continue;
                }
                if wrong != right {
                    let is_ascii_word = wrong.is_ascii()
                        && wrong
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '-' || c == '_');
                    rules.push(ReplacementRule {
                        wrong: wrong.to_string(),
                        right: right.to_string(),
                        is_ascii_word,
                    });
                }
                if !hints.iter().any(|h| h == right) {
                    hints.push(right.to_string());
                }
            } else if !hints.iter().any(|h| h == line) {
                hints.push(line.to_string());
            }
        }

        // Longest wrong phrase first so specific phrases beat shorter substrings.
        rules.sort_by(|a, b| {
            b.wrong
                .chars()
                .count()
                .cmp(&a.wrong.chars().count())
                .then_with(|| a.wrong.cmp(&b.wrong))
        });

        Self { rules, hints }
    }

    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    pub fn hint_count(&self) -> usize {
        self.hints.len()
    }

    pub fn prompt_hints(&self, max_terms: usize) -> Vec<String> {
        self.hints.iter().take(max_terms).cloned().collect()
    }

    pub fn apply(&self, input: &str) -> String {
        let mut out = strip_sensevoice_tags(input);
        for rule in &self.rules {
            if rule.is_ascii_word {
                out = replace_ascii_case_insensitive_bounded(&out, &rule.wrong, &rule.right);
            } else {
                out = out.replace(&rule.wrong, &rule.right);
            }
        }
        out.trim().to_string()
    }
}

/// Removes `<think>...</think>` reasoning blocks emitted by thinking LLMs (e.g. Qwen3, DeepSeek-R1),
/// including unclosed trailing `<think>...` if truncated by token/time limit.
pub fn strip_thinking_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("<think>") {
        out.push_str(&rest[..start]);
        let after = &rest[start + "<think>".len()..];
        if let Some(end) = after.find("</think>") {
            rest = &after[end + "</think>".len()..];
        } else {
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// Removes SenseVoice metadata tokens like `<|zh|>`, `<|NEUTRAL|>`, `<|Speech|>`, `<|withitn|>`.
pub fn strip_sensevoice_tags(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("<|") {
        result.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find("|>") {
            rest = &after_open[end + 2..];
        } else {
            result.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    result.push_str(rest);
    result.trim().to_string()
}

fn is_ascii_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn replace_ascii_case_insensitive_bounded(text: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() || text.len() < needle.len() {
        return text.to_string();
    }
    let text_bytes = text.as_bytes();
    let needle_lower: Vec<u8> = needle.bytes().map(|b| b.to_ascii_lowercase()).collect();
    let nlen = needle_lower.len();

    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text_bytes.len() {
        if i + nlen <= text_bytes.len()
            && text_bytes[i..i + nlen]
                .iter()
                .zip(needle_lower.iter())
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            let left_ok = i == 0 || !is_ascii_word_char(text_bytes[i - 1]);
            let right_ok =
                i + nlen == text_bytes.len() || !is_ascii_word_char(text_bytes[i + nlen]);
            if left_ok && right_ok {
                out.push_str(replacement);
                i += nlen;
                continue;
            }
        }
        // Advance by one UTF-8 character safely.
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_sensevoice_special_tags() {
        let raw = "<|zh|><|NEUTRAL|><|Speech|><|withitn|>今天天气真不错。";
        assert_eq!(strip_sensevoice_tags(raw), "今天天气真不错。");
    }

    #[test]
    fn hotword_replacer_handles_cjk_and_bounded_ascii() {
        let tsv = "\
# comment
Cloud Code\tClaude Code
go\tGo
克劳德\tClaude
GPUStack
";
        let rep = HotwordReplacer::parse_tsv(tsv);
        assert_eq!(rep.rule_count(), 3);
        assert_eq!(rep.hint_count(), 4);
        assert_eq!(
            rep.apply("我在用 cloud code 和克劳德，good go 语言"),
            "我在用 Claude Code 和Claude，good Go 语言"
        );
    }

    #[test]
    fn longest_match_wins_deterministically() {
        let tsv = "云\tCloud\n云代码\tClaude Code\n";
        let rep = HotwordReplacer::parse_tsv(tsv);
        assert_eq!(rep.apply("打开云代码"), "打开Claude Code");
    }

    #[test]
    fn strips_utf8_bom_on_comment_and_rule_lines() {
        let tsv = "\u{feff}# 注释行\r\n\u{feff}Cloud Code\tClaude Code\r\n";
        let rep = HotwordReplacer::parse_tsv(tsv);
        assert_eq!(rep.rule_count(), 1);
        assert_eq!(rep.hint_count(), 1);
        assert_eq!(rep.apply("用 cloud code"), "用 Claude Code");
    }

    #[test]
    fn strips_qwen_thinking_blocks() {
        assert_eq!(
            strip_thinking_blocks("<think>分析一下用户的口语</think>\n帮我打开终端。"),
            "帮我打开终端。"
        );
        assert_eq!(
            strip_thinking_blocks("前半句<think>未闭合的思考内容"),
            "前半句"
        );
    }
}

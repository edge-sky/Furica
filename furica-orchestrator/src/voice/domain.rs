//! Conservative rules for recognized voice input, independent of STT providers.

/// Remove unambiguous, separated hesitation sounds without rewriting instructions.
/// An isolated 嗯 remains a confirmation. Quoted text and ambiguous discourse
/// words (那个 / 就是 / 然后) keep their original meaning and spelling.
pub(crate) fn normalize_transcript(text: &str) -> String {
    let chars: Vec<_> = text.trim().chars().collect();
    let mut output = String::new();
    let mut quote = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(end) = quote {
            output.push(c);
            if c == end {
                quote = None;
            }
            i += 1;
            continue;
        }
        quote = match c {
            '“' => Some('”'),
            '‘' => Some('’'),
            '「' => Some('」'),
            '『' => Some('』'),
            '"' | '\'' | '`' => Some(c),
            _ => None,
        };
        if hesitation(c) && (i == 0 || separator(chars[i - 1])) {
            let mut end = i + 1;
            while end < chars.len() && hesitation(chars[end]) {
                end += 1;
            }
            let bounded = end == chars.len() || separator(chars[end]);
            let confirmation = chars[i..end].iter().all(|&c| c == '嗯')
                && !chars[end..]
                    .iter()
                    .any(|&c| c.is_alphanumeric() && !hesitation(c));
            if bounded && !confirmation {
                while end < chars.len() && soft_separator(chars[end]) {
                    end += 1;
                }
                if end == chars.len() || matches!(chars[end], '。' | '.' | '！' | '!' | '？' | '?')
                {
                    output.truncate(output.trim_end_matches(soft_separator).len());
                }
                i = end;
                continue;
            }
        }
        output.push(c);
        i += 1;
    }
    if output.chars().any(char::is_alphanumeric) {
        output.trim().to_owned()
    } else {
        String::new()
    }
}

fn hesitation(c: char) -> bool {
    matches!(c, '呃' | '额' | '嗯')
}

fn soft_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, ',' | '，' | '、' | '…' | '⋯' | '~' | '～' | '—')
}

fn separator(c: char) -> bool {
    soft_separator(c)
        || matches!(
            c,
            '.' | '。' | '!' | '！' | '?' | '？' | ';' | '；' | ':' | '：'
        )
}

#[cfg(test)]
mod tests {
    use super::normalize_transcript;

    #[test]
    fn cleans_hesitations_and_prunes_empty_voice_input() {
        for (input, expected) in [
            ("呃，帮我打开", "帮我打开"),
            ("嗯，帮我打开", "帮我打开"),
            ("帮我，呃，打开文件", "帮我，打开文件"),
            ("帮我打开，额。", "帮我打开。"),
            ("呃……额，", ""),
            (" \n。！？… ", ""),
            ("", ""),
            ("呃 uh open", "uh open"),
        ] {
            assert_eq!(normalize_transcript(input), expected, "{input}");
        }
    }

    #[test]
    fn preserves_confirmations_commands_words_and_quoted_literals() {
        for input in [
            "嗯",
            "嗯嗯。",
            "好",
            "不",
            "停",
            "不要",
            "那个文件",
            "就是这个",
            "然后打开",
            "额外额度",
            "呃逆",
            "唔好",
            "啊",
            "哦",
            "谢谢观看",
            "把呃替换为嗯",
            "输出“呃，嗯”",
            "说：‘嗯’",
            " 不是这个 ",
            "don't delete this",
        ] {
            assert_eq!(normalize_transcript(input), input.trim(), "{input}");
        }
    }
}

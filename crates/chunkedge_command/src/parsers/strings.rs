use bevy_derive::Deref;

use super::Parser;
use crate::parsers::{CommandArg, CommandArgParseError, ParseInput};

impl CommandArg for String {
    fn parse_arg(input: &mut ParseInput) -> Result<Self, CommandArgParseError> {
        input.skip_whitespace();
        let word = input.peek_word();
        if word.is_empty() {
            return Err(CommandArgParseError::InvalidArgLength);
        }
        // Brigadier's StringReader.isAllowedInUnquotedString.
        if !word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+'))
        {
            return Err(CommandArgParseError::InvalidArgument {
                expected: "unquoted word".to_owned(),
                got: word.to_owned(),
            });
        }
        input.advance_n_bytes(word.len());
        Ok(word.to_owned())
    }

    fn display() -> Parser<'static> {
        Parser::Word
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deref)]
pub struct GreedyString(pub String);

impl CommandArg for GreedyString {
    fn parse_arg(input: &mut ParseInput) -> Result<Self, CommandArgParseError> {
        input.skip_whitespace();
        Ok(GreedyString(
            match input.pop_all() {
                Some(s) => s,
                None => return Err(CommandArgParseError::InvalidArgLength),
            }
            .to_owned(),
        ))
    }

    fn display() -> Parser<'static> {
        Parser::GreedyString
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deref)]
pub struct QuotableString(pub String);

impl CommandArg for QuotableString {
    fn parse_arg(input: &mut ParseInput) -> Result<Self, CommandArgParseError> {
        input.skip_whitespace();
        match input.peek() {
            Some(delimiter @ ('"' | '\'')) => {
                input.pop();
                let mut s = String::new();
                while let Some(c) = input.pop() {
                    if c == delimiter {
                        return Ok(QuotableString(s));
                    }
                    if c == '\\' {
                        let escaped = input.peek().ok_or(CommandArgParseError::InvalidArgLength)?;
                        if escaped != delimiter && escaped != '\\' {
                            return Err(CommandArgParseError::InvalidArgument {
                                expected: format!("escaped {delimiter} or backslash"),
                                got: escaped.to_string(),
                            });
                        }
                        input.pop();
                        s.push(escaped);
                    } else {
                        s.push(c);
                    }
                }
                Err(CommandArgParseError::InvalidArgLength)
            }
            Some(_) => Ok(QuotableString(String::parse_arg(input)?)),
            None => Err(CommandArgParseError::InvalidArgLength),
        }
    }

    fn display() -> Parser<'static> {
        Parser::QuotedString
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unquoted_words() {
        assert_eq!(String::arg_from_str("Az09_-.+").unwrap(), "Az09_-.+");
        for word in ["", "  ", "a:b", "a/b", "@p", "café", "a!", "\"abc\""] {
            assert!(String::arg_from_str(word).is_err(), "{word:?}");
        }
        assert!(QuotableString::arg_from_str("a:b").is_err());
        assert_eq!(
            QuotableString::arg_from_str("\"a:b café\"").unwrap().0,
            "a:b café"
        );
        assert_eq!(
            GreedyString::arg_from_str("a:b café").unwrap().0,
            "a:b café"
        );
    }

    #[test]
    fn quoted_strings_only_escape_the_active_quote_and_backslash() {
        for (input, expected) in [
            ("'abc'", "abc"),
            ("''", ""),
            (r#"'a\'b"c\\d'"#, r#"a'b"c\d"#),
            (r#""a\"b'c\\d""#, r#"a"b'c\d"#),
        ] {
            assert_eq!(QuotableString::arg_from_str(input).unwrap().0, expected);
        }
        for input in [r#""a\q""#, r#"'a\"'"#, r#""a\'""#, "'a\\", "'abc"] {
            assert!(QuotableString::arg_from_str(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn test_quotable_string() {
        let mut input = ParseInput::new("\"hello world\"");
        assert_eq!(
            "hello world",
            QuotableString::parse_arg(&mut input).unwrap().0
        );
        assert!(input.is_done());

        let mut input = ParseInput::new("\"hello w\"orld");
        assert_eq!("hello w", QuotableString::parse_arg(&mut input).unwrap().0);
        assert!(!input.is_done());

        let mut input = ParseInput::new("hello world\"");
        assert_eq!("hello", QuotableString::parse_arg(&mut input).unwrap().0);
        assert!(!input.is_done());
    }

    #[test]
    fn test_greedy_string() {
        let mut input = ParseInput::new("hello world");
        assert_eq!(
            "hello world",
            GreedyString::parse_arg(&mut input).unwrap().0
        );
        assert!(input.is_done());
    }
    #[test]
    fn test_string() {
        let mut input = ParseInput::new("hello world");
        assert_eq!("hello", String::parse_arg(&mut input).unwrap());
        assert_eq!("world", String::parse_arg(&mut input).unwrap());
        assert!(input.is_done());
    }
}

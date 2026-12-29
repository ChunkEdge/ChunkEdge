use super::Parser;
use crate::parsers::entity_selector::{EntitySelector, EntitySelectors};
use crate::parsers::{CommandArg, CommandArgParseError, ParseInput};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ScoreHolder {
    Entity(EntitySelector),
    #[default]
    All,
}

impl CommandArg for ScoreHolder {
    fn parse_arg(input: &mut ParseInput) -> Result<Self, CommandArgParseError> {
        input.skip_whitespace();
        if input.peek() == Some('@') {
            return EntitySelector::parse_arg(input).map(Self::Entity);
        }

        match input.pop_word() {
            "" => Err(CommandArgParseError::InvalidArgLength),
            "*" => Ok(Self::All),
            name => Ok(Self::Entity(EntitySelector::SimpleSelector(
                EntitySelectors::SinglePlayer(name.to_owned()),
            ))),
        }
    }

    fn display() -> Parser<'static> {
        Parser::ScoreHolder {
            allow_multiple: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_players_and_wildcards_consume_one_argument() {
        for name in ["#global", "*counter", "*"] {
            let text = format!("{name} objective");
            let mut input = ParseInput::new(&text);
            let expected = if name == "*" {
                ScoreHolder::All
            } else {
                ScoreHolder::Entity(EntitySelector::SimpleSelector(
                    EntitySelectors::SinglePlayer(name.to_owned()),
                ))
            };
            assert_eq!(ScoreHolder::parse_arg(&mut input).unwrap(), expected);
            assert_eq!(String::parse_arg(&mut input).unwrap(), "objective");
            assert!(input.is_done());
        }
    }

    #[test]
    fn selectors_use_the_entity_parser() {
        let selector = "@e[type=pig, limit=1]";
        assert_eq!(
            ScoreHolder::arg_from_str(selector).unwrap(),
            ScoreHolder::Entity(EntitySelector::arg_from_str(selector).unwrap())
        );
        assert!(ScoreHolder::arg_from_str("@x").is_err());
        assert!(ScoreHolder::arg_from_str(" ").is_err());
    }
}

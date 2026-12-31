use bevy_derive::Deref;

use super::Parser;
use crate::parsers::vec2::Vec2;
use crate::parsers::{CommandArg, CommandArgParseError, ParseInput};

#[derive(Debug, Clone, Copy, PartialEq, Default, Deref)]
pub struct Rotation(pub Vec2<false>);

impl CommandArg for Rotation {
    fn parse_arg(input: &mut ParseInput) -> Result<Self, CommandArgParseError> {
        Vec2::parse_arg(input).map(Self)
    }

    fn display() -> Parser<'static> {
        Parser::Rotation
    }
}

use super::{Parser, parse_horizontal_coordinate};
use crate::parsers::{AbsoluteOrRelative, CommandArg, CommandArgParseError, ParseInput};

/// A position that centers absolute integer inputs on both coordinates (X and Z).
/// Use `Vec2<false>` to disable block centering.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vec2<const CENTER_CORRECT: bool = true> {
    pub x: AbsoluteOrRelative<f64>,
    pub y: AbsoluteOrRelative<f64>,
}

impl<const CENTER_CORRECT: bool> CommandArg for Vec2<CENTER_CORRECT> {
    fn parse_arg(input: &mut ParseInput) -> Result<Self, CommandArgParseError> {
        let x = parse_horizontal_coordinate(input, CENTER_CORRECT)?;
        let y = parse_horizontal_coordinate(input, CENTER_CORRECT)?;

        Ok(Vec2 { x, y })
    }

    fn display() -> Parser<'static> {
        Parser::Vec2 {
            center_correct: CENTER_CORRECT,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AbsoluteOrRelative::{Absolute, Relative};

    #[test]
    fn centers_only_absolute_integer_coordinates() {
        let pos: Vec2 = Vec2::arg_from_str("  -3  0").unwrap();
        assert_eq!((pos.x, pos.y), (Absolute(-2.5), Absolute(0.5)));
        let pos: Vec2 = Vec2::arg_from_str("~2 10.0").unwrap();
        assert_eq!((pos.x, pos.y), (Relative(2.0), Absolute(10.0)));
        assert_eq!(
            <Vec2>::display(),
            Parser::Vec2 {
                center_correct: true
            }
        );

        let pos = Vec2::<false>::arg_from_str("-3 0").unwrap();
        assert_eq!((pos.x, pos.y), (Absolute(-3.0), Absolute(0.0)));
        assert_eq!(
            Vec2::<false>::display(),
            Parser::Vec2 {
                center_correct: false
            }
        );
    }

    #[test]
    fn preserves_fractional_coordinates_near_the_world_border() {
        let pos = <Vec2>::arg_from_str("29999999 ~0.25").unwrap();
        assert_eq!(pos.x, Absolute(29_999_999.5));
        assert_eq!(pos.y.get(-29_999_999.0), -29_999_998.75);
    }

    #[test]
    fn test_vec2() {
        let mut input = ParseInput::new("~-1.5 2.5");
        assert_eq!(
            <Vec2>::parse_arg(&mut input).unwrap(),
            Vec2 {
                x: AbsoluteOrRelative::Relative(-1.5),
                y: AbsoluteOrRelative::Absolute(2.5),
            }
        );
        assert!(input.is_done());

        let mut input = ParseInput::new("-1.5 ~2.5 ");
        assert_eq!(
            <Vec2>::parse_arg(&mut input).unwrap(),
            Vec2 {
                x: AbsoluteOrRelative::Absolute(-1.5),
                y: AbsoluteOrRelative::Relative(2.5),
            }
        );
        assert!(!input.is_done());

        let mut input = ParseInput::new("-1.5 2.5 3.5");
        assert_eq!(
            <Vec2>::parse_arg(&mut input).unwrap(),
            Vec2 {
                x: AbsoluteOrRelative::Absolute(-1.5),
                y: AbsoluteOrRelative::Absolute(2.5),
            }
        );
        assert!(!input.is_done());
    }
}

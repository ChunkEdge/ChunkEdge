use super::{Parser, parse_horizontal_coordinate};
use crate::parsers::{AbsoluteOrRelative, CommandArg, CommandArgParseError, ParseInput};

/// A position that centers absolute integer inputs on X and Z, leaving Y unchanged.
/// Use `Vec3<false>` to disable block centering.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vec3<const CENTER_CORRECT: bool = true> {
    pub x: AbsoluteOrRelative<f64>,
    pub y: AbsoluteOrRelative<f64>,
    pub z: AbsoluteOrRelative<f64>,
}

impl<const CENTER_CORRECT: bool> CommandArg for Vec3<CENTER_CORRECT> {
    fn parse_arg(input: &mut ParseInput) -> Result<Self, CommandArgParseError> {
        let x = parse_horizontal_coordinate(input, CENTER_CORRECT)?;
        let y = AbsoluteOrRelative::<f64>::parse_arg(input)?;
        let z = parse_horizontal_coordinate(input, CENTER_CORRECT)?;

        Ok(Vec3 { x, y, z })
    }

    fn display() -> Parser<'static> {
        Parser::Vec3 {
            center_correct: CENTER_CORRECT,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AbsoluteOrRelative::{Absolute, Relative};

    #[test]
    fn centers_only_horizontal_absolute_integers() {
        let pos: Vec3 = Vec3::arg_from_str("10 64 -20").unwrap();
        assert_eq!(
            (pos.x, pos.y, pos.z),
            (Absolute(10.5), Absolute(64.0), Absolute(-19.5))
        );
        let pos: Vec3 = Vec3::arg_from_str("10.0 ~ ~-2").unwrap();
        assert_eq!(
            (pos.x, pos.y, pos.z),
            (Absolute(10.0), Relative(0.0), Relative(-2.0))
        );
        assert_eq!(
            <Vec3>::display(),
            Parser::Vec3 {
                center_correct: true
            }
        );

        let pos = Vec3::<false>::arg_from_str("10 64 -20").unwrap();
        assert_eq!(
            (pos.x, pos.y, pos.z),
            (Absolute(10.0), Absolute(64.0), Absolute(-20.0))
        );
        assert_eq!(
            Vec3::<false>::display(),
            Parser::Vec3 {
                center_correct: false
            }
        );
    }

    #[test]
    fn centers_large_coordinates_without_rounding_to_adjacent_blocks() {
        let pos = <Vec3>::arg_from_str("8388609 64 -8388609").unwrap();
        assert_eq!(pos.x, Absolute(8_388_609.5));
        assert_eq!(pos.z, Absolute(-8_388_608.5));
    }

    #[test]
    fn test_vec3() {
        let mut input = ParseInput::new("~-1.5 2.5 3.5");
        assert_eq!(
            <Vec3>::parse_arg(&mut input).unwrap(),
            Vec3 {
                x: AbsoluteOrRelative::Relative(-1.5),
                y: AbsoluteOrRelative::Absolute(2.5),
                z: AbsoluteOrRelative::Absolute(3.5)
            }
        );
        assert!(input.is_done());

        let mut input = ParseInput::new("-1.5 ~2.5 3.5 ");
        assert_eq!(
            <Vec3>::parse_arg(&mut input).unwrap(),
            Vec3 {
                x: AbsoluteOrRelative::Absolute(-1.5),
                y: AbsoluteOrRelative::Relative(2.5),
                z: AbsoluteOrRelative::Absolute(3.5)
            }
        );
        assert!(!input.is_done());

        let mut input = ParseInput::new("-1.5 2.5 ~3.5 4.5");
        assert_eq!(
            <Vec3>::parse_arg(&mut input).unwrap(),
            Vec3 {
                x: AbsoluteOrRelative::Absolute(-1.5),
                y: AbsoluteOrRelative::Absolute(2.5),
                z: AbsoluteOrRelative::Relative(3.5)
            }
        );
        assert!(!input.is_done());
    }
}

//! The receiver's positions to and from degrees and meters.

use gps_tools_common::geo::{Geodetic, OutOfRange};
use gps_types::units::{Centimeters, MilliArcSeconds};

use crate::m12::Position;

const MAS_PER_DEGREE: f64 = 3_600_000.0;
const CENTIMETERS_PER_METER: f64 = 100.0;

/// Rounded to the receiver's units.
impl TryFrom<Geodetic> for Position {
    type Error = OutOfRange;

    fn try_from(at: Geodetic) -> Result<Self, OutOfRange> {
        let mas = |degrees: f64| round_to_i32(degrees * MAS_PER_DEGREE).map(MilliArcSeconds);
        let position = Self {
            latitude: mas(at.latitude_deg)?,
            longitude: mas(at.longitude_deg)?,
            height: Centimeters(round_to_i32(at.ellipsoid_height_m * CENTIMETERS_PER_METER)?),
        };
        if position.in_range() { Ok(position) } else { Err(OutOfRange) }
    }
}

impl From<Position> for Geodetic {
    fn from(position: Position) -> Self {
        Self {
            latitude_deg: f64::from(position.latitude.0) / MAS_PER_DEGREE,
            longitude_deg: f64::from(position.longitude.0) / MAS_PER_DEGREE,
            ellipsoid_height_m: f64::from(position.height.0) / CENTIMETERS_PER_METER,
        }
    }
}

fn round_to_i32(value: f64) -> Result<i32, OutOfRange> {
    let rounded = value.round();
    if rounded.is_finite() && rounded >= f64::from(i32::MIN) && rounded <= f64::from(i32::MAX) {
        #[expect(clippy::cast_possible_truncation, reason = "checked to be within i32 just above")]
        Ok(rounded as i32)
    } else {
        Err(OutOfRange)
    }
}

#[cfg(test)]
mod tests {
    use super::{Centimeters, Geodetic, MilliArcSeconds, OutOfRange, Position};

    #[test]
    fn converts_degrees_and_meters_to_receiver_units_and_back() {
        let at = Geodetic { latitude_deg: 10.5, longitude_deg: -20.25, ellipsoid_height_m: -12.345 };
        let position = Position {
            latitude: MilliArcSeconds(37_800_000),
            longitude: MilliArcSeconds(-72_900_000),
            height: Centimeters(-1_235),
        };
        assert_eq!(Position::try_from(at), Ok(position));
        assert_eq!(Geodetic::from(position), Geodetic { ellipsoid_height_m: -12.35, ..at });
    }

    #[test]
    fn rejects_out_of_range() {
        let bad = Geodetic { latitude_deg: 91.0, longitude_deg: 0.0, ellipsoid_height_m: 0.0 };
        assert_eq!(Position::try_from(bad), Err(OutOfRange));
        let nan = Geodetic { latitude_deg: f64::NAN, longitude_deg: 0.0, ellipsoid_height_m: 0.0 };
        assert_eq!(Position::try_from(nan), Err(OutOfRange));
    }
}

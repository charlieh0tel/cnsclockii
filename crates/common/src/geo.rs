//! Positions in degrees and meters, as a person writes them, and distances
//! between two.

use thiserror::Error;

/// The mean Earth radius, for distances of meters between near positions.
const EARTH_RADIUS_M: f64 = 6_371_000.0;
/// What a position may be: the M12+ guide's ranges (p. 94).
const LATITUDE_MAX_DEG: f64 = 90.0;
const LONGITUDE_MAX_DEG: f64 = 180.0;
const HEIGHT_RANGE_M: std::ops::RangeInclusive<f64> = -1_000.0..=18_000.0;

/// A position as written in a file or on the command line: degrees north
/// and east, and height above the WGS 84 ellipsoid in meters.  Its `Debug`
/// never shows the coordinates.
#[derive(Clone, Copy, PartialEq)]
pub struct Geodetic {
    pub latitude_deg: f64,
    pub longitude_deg: f64,
    pub ellipsoid_height_m: f64,
}

impl std::fmt::Debug for Geodetic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Geodetic(withheld)")
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
#[error(
    "the position is outside the receiver's ranges (latitude 90, longitude 180 degrees, height -1000 to 18000 m)"
)]
pub struct OutOfRange;

impl Geodetic {
    /// Refuses a coordinate out of range, or not a number.
    pub fn check(self) -> Result<(), OutOfRange> {
        let inside = self.latitude_deg.abs() <= LATITUDE_MAX_DEG
            && self.longitude_deg.abs() <= LONGITUDE_MAX_DEG
            && HEIGHT_RANGE_M.contains(&self.ellipsoid_height_m);
        if inside { Ok(()) } else { Err(OutOfRange) }
    }
}

/// How far `a` is from `b`: horizontal and vertical (up positive), meters.
#[must_use]
pub fn offset_m(a: Geodetic, b: Geodetic) -> (f64, f64) {
    let north = (a.latitude_deg - b.latitude_deg).to_radians() * EARTH_RADIUS_M;
    let east =
        (a.longitude_deg - b.longitude_deg).to_radians() * EARTH_RADIUS_M * b.latitude_deg.to_radians().cos();
    (north.hypot(east), a.ellipsoid_height_m - b.ellipsoid_height_m)
}

#[cfg(test)]
mod tests {
    use super::{Geodetic, OutOfRange, offset_m};

    const ORIGIN: Geodetic = Geodetic { latitude_deg: 0.0, longitude_deg: 0.0, ellipsoid_height_m: 0.0 };

    #[test]
    fn rejects_out_of_range() {
        assert_eq!(ORIGIN.check(), Ok(()));
        for bad in [
            Geodetic { latitude_deg: 91.0, ..ORIGIN },
            Geodetic { latitude_deg: f64::NAN, ..ORIGIN },
            Geodetic { longitude_deg: -181.0, ..ORIGIN },
            Geodetic { ellipsoid_height_m: 18_001.0, ..ORIGIN },
        ] {
            assert_eq!(bad.check(), Err(OutOfRange));
        }
    }

    /// An arc second of latitude on the mean-radius sphere, meters.
    const ARC_SECOND_M: f64 = 30.887;
    const ARC_SECOND_DEG: f64 = 1.0 / 3_600.0;
    /// [`ARC_SECOND_M`]'s rounding.
    const ARC_SECOND_TOLERANCE_M: f64 = 0.001;
    const HEIGHT_M: f64 = -0.19;
    /// Where an arc second of longitude is half one of latitude.
    const HALF_COSINE_DEG: f64 = 60.0;

    #[test]
    fn offsets_in_meters() {
        let north = Geodetic { latitude_deg: ARC_SECOND_DEG, ellipsoid_height_m: HEIGHT_M, ..ORIGIN };
        let (horizontal, vertical) = offset_m(north, ORIGIN);
        assert!((horizontal - ARC_SECOND_M).abs() < ARC_SECOND_TOLERANCE_M, "{horizontal}");
        assert!((vertical - HEIGHT_M).abs() < f64::EPSILON);
        let base = Geodetic { latitude_deg: HALF_COSINE_DEG, ..ORIGIN };
        let (east, _) = offset_m(Geodetic { longitude_deg: ARC_SECOND_DEG, ..base }, base);
        assert!((east - ARC_SECOND_M / 2.0).abs() < ARC_SECOND_TOLERANCE_M, "{east}");
    }
}

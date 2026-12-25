//! The CNS clock's board revisions by serial number, and each one's
//! internal receiver delay: antenna input to 1PPS connector, front or
//! rear (CNS Clock II manual, 2024, p. 124, "Setting the Internal
//! Receiver Delay").

use smartclock_gps::units::Nanoseconds;

/// A run of serial numbers sharing one board revision.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Revision {
    /// As the manual names it.
    pub(crate) name: &'static str,
    first: u32,
    last: u32,
    pub(crate) internal_delay: Nanoseconds<u32>,
    /// The manual marks the delay "estimated".
    pub(crate) estimated: bool,
}

const ESTIMATED: bool = true;
const MEASURED: bool = false;

/// The manual's table, ascending.  Revisions A and C have no serial
/// numbers there.  Rev H is printed "404266 - 404138"; 404318 ends it,
/// as Rev I starts at 404319.  Rev M is "404426 -"; 404999 ends it here,
/// the last of the 404 serials.
const REVISIONS: [Revision; 12] = [
    Revision {
        name: "original CNS Clock",
        first: 801_001,
        last: 801_455,
        internal_delay: Nanoseconds(8),
        estimated: MEASURED,
    },
    Revision {
        name: "Rev B",
        first: 404_001,
        last: 404_028,
        internal_delay: Nanoseconds(53),
        estimated: ESTIMATED,
    },
    Revision {
        name: "Rev D",
        first: 404_029,
        last: 404_055,
        internal_delay: Nanoseconds(53),
        estimated: ESTIMATED,
    },
    Revision {
        name: "Rev E",
        first: 404_056,
        last: 404_108,
        internal_delay: Nanoseconds(53),
        estimated: ESTIMATED,
    },
    Revision {
        name: "Rev F",
        first: 404_109,
        last: 404_159,
        internal_delay: Nanoseconds(53),
        estimated: ESTIMATED,
    },
    Revision {
        name: "Rev G",
        first: 404_160,
        last: 404_265,
        internal_delay: Nanoseconds(53),
        estimated: ESTIMATED,
    },
    Revision {
        name: "Rev H",
        first: 404_266,
        last: 404_318,
        internal_delay: Nanoseconds(53),
        estimated: ESTIMATED,
    },
    Revision {
        name: "Rev I",
        first: 404_319,
        last: 404_344,
        internal_delay: Nanoseconds(97),
        estimated: ESTIMATED,
    },
    Revision {
        name: "Rev J",
        first: 404_345,
        last: 404_371,
        internal_delay: Nanoseconds(97),
        estimated: MEASURED,
    },
    Revision {
        name: "Rev K",
        first: 404_372,
        last: 404_398,
        internal_delay: Nanoseconds(97),
        estimated: MEASURED,
    },
    Revision {
        name: "Rev L",
        first: 404_399,
        last: 404_425,
        internal_delay: Nanoseconds(48),
        estimated: MEASURED,
    },
    Revision {
        name: "Rev M",
        first: 404_426,
        last: 404_999,
        internal_delay: Nanoseconds(48),
        estimated: MEASURED,
    },
];

impl Revision {
    fn holds(&self, serial: u32) -> bool {
        (self.first..=self.last).contains(&serial)
    }
}

/// The revision a serial number falls in; none outside the table.
pub(crate) fn by_serial(serial: u32) -> Option<&'static Revision> {
    REVISIONS.iter().find(|revision| revision.holds(serial))
}

#[cfg(test)]
mod tests {
    use super::{REVISIONS, by_serial};

    #[test]
    fn each_revision_holds_its_ends() {
        for revision in &REVISIONS {
            assert_eq!(by_serial(revision.first), Some(revision));
            assert_eq!(by_serial(revision.last), Some(revision));
        }
    }

    #[test]
    fn clock_ii_revisions_are_contiguous() {
        for pair in REVISIONS[1..].windows(2) {
            assert_eq!(pair[0].last + 1, pair[1].first, "{}", pair[1].name);
        }
    }

    #[test]
    fn serials_outside_the_table_are_none() {
        let original = &REVISIONS[0];
        let first_clock_ii = &REVISIONS[1];
        let newest = &REVISIONS[REVISIONS.len() - 1];
        assert_eq!(by_serial(first_clock_ii.first - 1), None);
        assert_eq!(by_serial(newest.last + 1), None);
        assert_eq!(by_serial(original.first - 1), None);
        assert_eq!(by_serial(original.last + 1), None);
    }
}

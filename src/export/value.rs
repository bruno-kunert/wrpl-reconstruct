//! Conversion of values that are recorded into values that every reader accepts.

use std::fmt::Debug;

use wrpl::ecs::EntityId;
use wrpl::recording::PacketProvenance;

use crate::mission::{ObjectiveClass, ObjectiveId};
use crate::players::PlayerId;
use crate::{GroundSource, Motion, PositionFrame, Provenance, replay_time};

/// The name of a variant without fields, or with a number or another such variant
/// as its field: `UnitStatusObserved` is `unit_status_observed` and `Unknown(7)` is
/// `unknown_7`.
pub(super) fn name(variant: impl Debug) -> String {
    let text = format!("{variant:?}");
    let mut name = String::with_capacity(text.len() + 8);
    let mut last = '(';
    for c in text.chars().filter(|&c| c != ')') {
        if c == '(' || c.is_ascii_uppercase() && last != '(' {
            name.push('_');
        }
        if c != '(' {
            name.push(c.to_ascii_lowercase());
        }
        last = c;
    }
    name
}

/// Each account at a slot has its own ID, so the number of the slot alone is none.
pub(super) fn player_id(id: PlayerId) -> String {
    format!("{}#{}", id.slot.0, id.occupancy)
}

pub(super) fn class_name(class: ObjectiveClass) -> &'static str {
    match class {
        ObjectiveClass::Zone => "zone",
        ObjectiveClass::Airfield => "airfield",
        ObjectiveClass::Task => "task",
    }
}

pub(super) fn objective_id(id: ObjectiveId) -> String {
    format!("{}:{}#{}", class_name(id.class), id.index, id.occurrence)
}

pub(super) fn entity_id(id: EntityId) -> String {
    format!("{}:{}", id.index(), id.generation())
}

pub(super) fn provenance(value: Provenance) -> &'static str {
    match value {
        Provenance::Observed => "observed",
        Provenance::Reconstructed => "reconstructed",
    }
}

pub(super) fn source(value: GroundSource) -> &'static str {
    match value {
        GroundSource::F074 => "f074",
        GroundSource::F073 => "f073",
    }
}

pub(super) fn carrier(value: &Motion) -> &'static str {
    match value {
        Motion::Aircraft(_) => "aircraft",
        Motion::Ground(ground) => source(ground.source),
    }
}

pub(super) fn frame(value: PositionFrame) -> &'static str {
    match value {
        PositionFrame::Absolute => "absolute",
        PositionFrame::DatumRelativeHeight => "datum_relative_height",
    }
}

/// Packet and time of a value that can be absent.
pub(super) fn place(at: Option<PacketProvenance>) -> (Option<u64>, Option<u32>) {
    (
        at.map(|at| at.stream_packet_index),
        at.and_then(replay_time),
    )
}

/// Checks the values of one row and collects the fields that cannot be given as
/// recorded.
#[derive(Default)]
pub(super) struct Check {
    fields: Vec<&'static str>,
}

impl Check {
    fn fail(&mut self, field: &'static str) {
        if !self.fields.contains(&field) {
            self.fields.push(field);
        }
    }

    /// `None` for a number that is not finite, which JSON does not have.
    pub(super) fn number(&mut self, field: &'static str, value: f32) -> Option<f32> {
        if !value.is_finite() {
            self.fail(field);
            return None;
        }
        Some(value)
    }

    /// `None` if any component is not finite.
    pub(super) fn vector<const N: usize>(
        &mut self,
        field: &'static str,
        value: [f32; N],
    ) -> Option<[f32; N]> {
        if !value.iter().all(|v| v.is_finite()) {
            self.fail(field);
            return None;
        }
        Some(value)
    }

    /// Replaces what is not UTF-8.
    pub(super) fn text(&mut self, field: &'static str, bytes: &[u8]) -> String {
        let text = String::from_utf8_lossy(bytes);
        if matches!(text, std::borrow::Cow::Owned(_)) {
            self.fail(field);
        }
        text.into_owned()
    }

    /// Text for a cell of a CSV file. A leading `'` keeps spreadsheets from reading
    /// it as a formula. Text that begins with `'` gets one too, so removing one
    /// always restores it. Control characters are replaced, except those that
    /// quoting covers.
    pub(super) fn cell(&mut self, field: &'static str, bytes: &[u8]) -> String {
        let mut text = self.text(field, bytes);
        let is_unsafe = |c: char| c.is_control() && !matches!(c, '\t' | '\r' | '\n');
        if text.contains(is_unsafe) {
            self.fail(field);
            text = text.replace(is_unsafe, "\u{fffd}");
        }
        const FORMULA: [char; 12] = [
            '=', '+', '-', '@', '\t', '\r', '\n', '\'', '＝', '＋', '－', '＠',
        ];
        if text.starts_with(FORMULA) {
            text.insert(0, '\'');
        }
        text
    }

    pub(super) fn finish(self) -> Option<String> {
        (!self.fields.is_empty()).then(|| self.fields.join(" "))
    }
}

/// The components of a vector as columns.
pub(super) fn columns<const N: usize>(vector: Option<[f32; N]>) -> [Option<f32>; N] {
    match vector {
        Some(vector) => vector.map(Some),
        None => [None; N],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projectiles::GuidanceKind;
    use crate::{AssociationGap, EntityGap, Issue, Metric, UnitState};

    #[test]
    fn names_follow_the_variants() {
        assert_eq!(name(Metric::GroundRecordF074), "ground_record_f074");
        assert_eq!(
            name(Issue::EcsRegistryBeforeEntry),
            "ecs_registry_before_entry"
        );
        assert_eq!(name(UnitState::Unknown(7)), "unknown_7");
        assert_eq!(name(GuidanceKind::Sns), "sns");
        let gap = AssociationGap::EntityAtObservation(EntityGap::BeforeEntry);
        assert_eq!(name(gap), "entity_at_observation_before_entry");
    }

    #[test]
    fn cells_cannot_be_formulas_and_can_be_restored() {
        for (text, cell) in [
            ("=1+1", "'=1+1"),
            ("+1", "'+1"),
            ("-1", "'-1"),
            ("@a", "'@a"),
            ("\t=1", "'\t=1"),
            ("\r\n=1", "'\r\n=1"),
            ("＝1", "'＝1"),
            ("'a", "''a"),
            ("a=1,\"b\"", "a=1,\"b\""),
            ("", ""),
        ] {
            let mut check = Check::default();
            assert_eq!(check.cell("name", text.as_bytes()), cell);
            assert_eq!(cell.strip_prefix('\'').unwrap_or(cell), text);
            assert_eq!(check.finish(), None);
        }
    }

    #[test]
    fn values_that_are_replaced_are_named() {
        let mut check = Check::default();
        assert_eq!(check.number("zoom", f32::NAN), None);
        assert_eq!(check.number("speed", -0.5), Some(-0.5));
        assert_eq!(check.vector("aim", [0.0, f32::INFINITY]), None);
        assert_eq!(check.text("name", b"a\xff"), "a\u{fffd}");
        assert_eq!(
            check.cell("name", b"\0\x1b[2J\xc2\x9b"),
            "\u{fffd}\u{fffd}[2J\u{fffd}"
        );
        assert_eq!(check.finish().as_deref(), Some("zoom aim name"));
    }
}

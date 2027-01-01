//! Recorded client aircraft cockpit telemetry (`0x5803 / 0xD04A`,
//! [`crate::Options::max_telemetry_samples`]).
//!
//! Available **only in client recordings** (absent from server recordings),
//! `0xD04A` ([`wrpl::mpi::ReplayFloatBank`]) is emitted at ~4 Hz for the
//! **recording player's** active aircraft when it has a cockpit object — never
//! for other aircraft in the battle, ground vehicles, or cockpit-less vehicles
//! (such as micro-drones). Each packet carries sparse `(index, value)` entries
//! from the client's cockpit indicator bank.
//!
//! Two recording rules shape every lookup on this stream:
//! 1. **Cockpit-dependent channels:** available channels depend on the active
//!    aircraft's cockpit instrumentation. Analog-cockpit aircraft emit
//!    airspeed, altimeter, attitude, G-load, AoA, fuel, and engine channels;
//!    modern glass-cockpit aircraft can omit analog flight instruments and
//!    emit mainly controls, throttle, RPM, gear, airbrake, and canopy channels.
//! 2. **Zero suppression and absence uncertainty (missing ≠ zero):** the
//!    recorder skips any gauge whose `|value| <= 1e-5`, and replay playback
//!    zeroes all slots before applying each packet. Consequently, an absent
//!    channel in a snapshot — or one that never appears in a recording (not in
//!    [`AircraftTelemetry::observed_channels`]) — remains **ambiguous** between
//!    unmounted on that cockpit and within `|value| <= 1e-5`. Missing channels
//!    must not be interpreted as zero, and the API never fabricates `0.0`.
//!
//! Recorded cockpit telemetry must remain distinct from derived vehicle
//! movement ([`crate::Track`]: `Pose::velocity` is world-frame velocity, not
//! true airspeed; `Pose::position[1]` is world Y elevation, not confirmed MSL
//! altitude).

use std::collections::BTreeSet;

use wrpl::mpi::ReplayFloatBank;
use wrpl::mpi::float_bank::{FloatChannel, channel};
use wrpl::recording::PacketProvenance;

use crate::budget::Budget;
use crate::clock::{Clock, TimeGap};
use crate::state::{Episode, Moment, Observation, PlayerSlot, Untimed};

/// Recorded client aircraft cockpit telemetry stream of a recording.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct AircraftTelemetry {
    /// Recorded `0xD04A` cockpit telemetry snapshots in packet order.
    pub samples: Vec<Observation<TelemetrySample>>,
    /// Snapshots beyond [`crate::Options::max_telemetry_samples`] or
    /// [`crate::Options::max_retained_bytes`].
    pub omitted: u64,
    /// Packet of the first omitted snapshot. The list ends there.
    pub ended: Option<PacketProvenance>,
    /// `0xD04A` or `0xD045` packets that failed to decode.
    pub decode_errors: u64,
    clock: Clock,
}

/// One recorded `0x5803 / 0xD04A` cockpit indicator snapshot.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct TelemetrySample {
    /// Live vehicle episode owned by the recording's local player at this
    /// packet, if established.
    pub episode: Option<Episode>,
    /// Sparse `(channel_index, value)` entries verbatim as recorded on the wire.
    pub entries: Box<[(u16, f32)]>,
}

impl TelemetrySample {
    /// Returns the recorded value for a raw channel index, or `None` if absent.
    ///
    /// `None` preserves the ambiguity between an unmounted gauge and a mounted
    /// gauge suppressed because `|value| <= 1e-5`.
    pub fn get(&self, index: u16) -> Option<f32> {
        self.entries
            .iter()
            .find(|&&(idx, _)| idx == index)
            .map(|&(_, val)| val)
    }

    /// Returns the first recorded value among `indices`, or `None` if none are present.
    fn first_of(&self, indices: &[u16]) -> Option<f32> {
        indices.iter().find_map(|&idx| self.get(idx))
    }

    /// Confirmed semantic classification for `index`, or `None` if unconfirmed
    /// or unknown.
    pub const fn channel(index: u16) -> Option<FloatChannel> {
        FloatChannel::from_index(index)
    }

    /// Recorded cockpit indicated airspeed in m/s (channels `0..=11`).
    ///
    /// Distinct from world-frame speed derived from [`crate::Pose::velocity`].
    pub fn ias_mps(&self) -> Option<f32> {
        self.first_of(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11])
    }

    /// Recorded cockpit Mach number (channels `453`, `457`).
    pub fn mach(&self) -> Option<f32> {
        self.first_of(&[channel::MACH, 457])
    }

    /// Recorded cockpit vertical speed (climb rate) in m/s (channel `39`).
    pub fn vertical_speed_mps(&self) -> Option<f32> {
        self.get(channel::VERTICAL_SPEED)
    }

    /// Unwrapped recorded cockpit altimeter reading (channels `42`, `45`).
    ///
    /// **Unit and datum caveat:** recorded in **cockpit-calibrated units**
    /// (`1.0 × m` on observed metric cockpits; `~3.28 × m` feet on observed
    /// imperial cockpits) and offset by an unrecorded map datum. Do not equate
    /// with confirmed MSL altitude or with world Y elevation
    /// ([`crate::Pose::position`]`[1]`).
    pub fn cockpit_altimeter(&self) -> Option<f32> {
        self.first_of(&[channel::ALTIMETER, 45])
    }

    /// Recorded cockpit altimeter mod 10,000 in cockpit-calibrated units
    /// (channels `40`, `43`). See [`Self::cockpit_altimeter`] for unit and
    /// datum caveats.
    pub fn cockpit_altimeter_mod_10k(&self) -> Option<f32> {
        self.first_of(&[channel::ALTIMETER_MOD_10K, 43])
    }

    /// Recorded cockpit radio altimeter reading in cockpit-calibrated units
    /// (channel `46`). Same meters-vs-feet cockpit unit caveat.
    pub fn cockpit_radio_altimeter(&self) -> Option<f32> {
        self.get(channel::RADIO_ALTIMETER)
    }

    /// Recorded cockpit compass heading in degrees `[0, 360)` (channels
    /// `64..=68`, `atan2(forward.x, forward.z)`).
    pub fn compass_degrees(&self) -> Option<f32> {
        self.first_of(&[64, 65, 66, 67, 68])
    }

    /// Recorded artificial-horizon pitch in degrees `[-90, 90]` (channels
    /// `53`, `55`, `57`). Smoothed; **negative when nose is up**.
    pub fn horizon_pitch_degrees(&self) -> Option<f32> {
        self.first_of(&[channel::HORIZON_PITCH, 55, 57])
    }

    /// Recorded artificial-horizon roll in degrees `[-180, 180]` (channels
    /// `52`, `54`, `56`). Smoothed, negated relative to aircraft bank.
    pub fn horizon_roll_degrees(&self) -> Option<f32> {
        self.first_of(&[channel::HORIZON_ROLL, 54, 56])
    }

    /// Recorded slip-ball indicator in degrees clamped to `[-8, 8]` (channels `58..=60`).
    pub fn slip_degrees(&self) -> Option<f32> {
        self.first_of(&[channel::SLIP_INDICATOR, 59, 60])
    }

    /// Recorded turn indicator: smoothed negated body yaw rate in rad/s (channels `61..=63`).
    pub fn turn_rate_rad_s(&self) -> Option<f32> {
        self.first_of(&[channel::TURN_RATE, 62, 63])
    }

    /// Recorded normal load factor in g (channel `482`).
    pub fn normal_g(&self) -> Option<f32> {
        self.get(channel::NORMAL_LOAD_FACTOR_G)
    }

    /// Running minimum normal load factor in g (channel `483`).
    pub fn normal_g_min(&self) -> Option<f32> {
        self.get(channel::NORMAL_LOAD_FACTOR_MIN_G)
    }

    /// Running maximum normal load factor in g (channel `484`).
    pub fn normal_g_max(&self) -> Option<f32> {
        self.get(channel::NORMAL_LOAD_FACTOR_MAX_G)
    }

    /// Recorded angle of attack in degrees (channel `485`).
    pub fn aoa_degrees(&self) -> Option<f32> {
        self.get(channel::ANGLE_OF_ATTACK_DEG)
    }

    /// Engine `engine` (`0..6`) throttle (`240..=245`; `0.0..=1.0` normal,
    /// `> 1.0` up to `1.1` = WEP / afterburner).
    pub fn throttle(&self, engine: usize) -> Option<f32> {
        (engine < 6).then(|| self.get(channel::ENGINE_THROTTLE_0 + engine as u16))?
    }

    /// Engine `engine` (`0..6`) RPM (`81..=86`).
    pub fn rpm(&self, engine: usize) -> Option<f32> {
        (engine < 6).then(|| self.get(channel::ENGINE_RPM_0 + engine as u16))?
    }

    /// Engine `engine` (`0..6`) oil temperature in °C (`135..=140`).
    pub fn oil_temperature_c(&self, engine: usize) -> Option<f32> {
        (engine < 6).then(|| self.get(channel::ENGINE_OIL_TEMP_C_0 + engine as u16))?
    }

    /// Engine `engine` (`0..6`) coolant temperature in °C on piston aircraft,
    /// or exhaust / jet-pipe temperature in °C on jet aircraft (`141..=146`).
    pub fn coolant_or_exhaust_temperature_c(&self, engine: usize) -> Option<f32> {
        (engine < 6)
            .then(|| self.get(channel::ENGINE_COOLANT_OR_EXHAUST_TEMP_C_0 + engine as u16))?
    }

    /// Remaining total fuel mass in kg (channels `195`, `196`).
    pub fn fuel_kg(&self) -> Option<f32> {
        self.first_of(&[channel::FUEL_MASS_KG, 196])
    }

    /// Engine `engine` (`0..6`) fuel flow in kg/min (`204..=209`).
    pub fn fuel_flow_kg_per_min(&self, engine: usize) -> Option<f32> {
        (engine < 6).then(|| self.get(channel::ENGINE_FUEL_FLOW_KG_PER_MIN_0 + engine as u16))?
    }

    /// Elevator stick input `[-1, 1]` (channels `23..=30`).
    pub fn stick_elevator(&self) -> Option<f32> {
        self.first_of(&[23, 24, 25, 26, 27, 28, 29, 30])
    }

    /// Aileron stick input `[-1, 1]` (channels `31..=38`).
    pub fn stick_ailerons(&self) -> Option<f32> {
        self.first_of(&[31, 32, 33, 34, 35, 36, 37, 38])
    }

    /// Rudder pedal input `[-1, 1]` (channels `13..=22`).
    pub fn pedals(&self) -> Option<f32> {
        self.first_of(&[13, 14, 15, 16, 17, 18, 19, 20, 21, 22])
    }

    /// Landing gear position `[0, 1]` (channels `225..=227`).
    pub fn gear(&self) -> Option<f32> {
        self.first_of(&[channel::LANDING_GEAR, 226, 227])
    }

    /// Flaps deployment `[0, 1]` (channels `231..=233`, `369..=371`).
    pub fn flaps(&self) -> Option<f32> {
        self.first_of(&[channel::FLAPS, 232, 233, channel::FLAPS_INDICATOR, 370, 371])
    }

    /// Airbrake deployment `[0, 1]` (channels `224`, `223`).
    pub fn airbrake(&self) -> Option<f32> {
        self.first_of(&[channel::AIRBRAKE_INDICATOR, channel::AIRBRAKE_LEVER])
    }

    /// Variable wing-sweep position `[0, 1]` (channels `365..=368`, `237..=238`).
    pub fn wing_sweep(&self) -> Option<f32> {
        self.first_of(&[
            channel::WING_SWEEP_INDICATOR,
            366,
            367,
            368,
            channel::WING_SWEEP_LEVER,
            238,
        ])
    }

    /// Cockpit canopy opening `[0, 1]` (channels `490..=505`).
    pub fn canopy(&self) -> Option<f32> {
        (490..=505).find_map(|idx| self.get(idx))
    }

    /// Weapon slot `slot` (`0..16`) remaining ammo counter (`330..=345`; `-1.0`
    /// denotes an unused slot).
    pub fn ammo_counter(&self, slot: usize) -> Option<f32> {
        (slot < 16).then(|| self.get(channel::WEAPON_AMMO_COUNTER_0 + slot as u16))?
    }
}

/// Why no client aircraft telemetry snapshot is known at a moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TelemetryGap {
    /// The reconstruction was made with [`crate::Options::max_telemetry_samples`] == 0.
    NotRequested,
    /// No snapshot was observed up to the moment. Ground vehicles, micro-drones,
    /// and server recordings emit none.
    NotObserved,
    /// A limit ended the telemetry stream before the moment ([`AircraftTelemetry::ended`]).
    Ended,
    /// A missing part lies at the moment or between the latest snapshot and the moment.
    MissingPart,
    /// The requested time is after the highest observed packet clock.
    AfterEnd,
    /// The packet clock does not identify a unique point (clock regression or untimed packet).
    Untimed,
}

impl From<Untimed> for TelemetryGap {
    fn from(_: Untimed) -> Self {
        Self::Untimed
    }
}

impl From<TimeGap> for TelemetryGap {
    fn from(gap: TimeGap) -> Self {
        match gap {
            TimeGap::MissingPart => Self::MissingPart,
            TimeGap::Regressed => Self::Untimed,
        }
    }
}

impl AircraftTelemetry {
    /// Latest recorded `0xD04A` snapshot at a moment, however old it is
    /// ([`Observation::freshness`]).
    pub fn at(&self, at: Moment) -> Result<&Observation<TelemetrySample>, TelemetryGap> {
        self.clock.check(at)?;
        if let Moment::Time(ms) = at
            && self.clock.highest_ms.is_none_or(|highest| ms > highest)
        {
            return Err(TelemetryGap::AfterEnd);
        }
        // Cap the visible prefix at the first missing part strictly after `at`
        // so untimed packets in a resumed part cannot poison pre-gap lookups.
        let until = self
            .clock
            .gaps
            .iter()
            .find(|gap| at.is_before(gap))
            .and_then(|gap| gap.next)
            .map(|next| next.stream_packet_index);
        if let Some(ended) = self.ended
            && until.is_none_or(|limit| ended.stream_packet_index < limit)
            && at.includes(ended)?
        {
            return Err(TelemetryGap::Ended);
        }
        let visible = match until {
            Some(limit) => {
                &self.samples[..self
                    .samples
                    .partition_point(|item| item.at.stream_packet_index < limit)]
            }
            None => &self.samples,
        };
        let Some(obs) = at.latest(visible, |item| Some(item.at))? else {
            if self.clock.entered_ms.is_some()
                || !self.clock.gaps.iter().all(|gap| at.is_before(gap))
            {
                return Err(TelemetryGap::MissingPart);
            }
            return Err(TelemetryGap::NotObserved);
        };
        if self.clock.gaps.iter().any(|gap| {
            gap.next
                .is_some_and(|next| next.stream_packet_index > obs.at.stream_packet_index)
                && !at.is_before(gap)
        }) {
            return Err(TelemetryGap::MissingPart);
        }
        Ok(obs)
    }

    /// Snapshots attributed to `episode` in packet order.
    pub fn for_episode(
        &self,
        episode: Episode,
    ) -> impl Iterator<Item = &Observation<TelemetrySample>> {
        self.samples
            .iter()
            .filter(move |obs| obs.value.episode == Some(episode))
    }

    /// Distinct channel indices emitted at least once in retained snapshots.
    ///
    /// Presence establishes that the channel was mounted and exceeded `1e-5`
    /// in at least one retained snapshot. Absence does **not** distinguish an
    /// unmounted gauge from one that stayed within `|value| <= 1e-5`
    /// throughout the recording.
    pub fn observed_channels(&self) -> BTreeSet<u16> {
        let mut set = BTreeSet::new();
        for obs in &self.samples {
            for &(idx, _) in &obs.value.entries {
                set.insert(idx);
            }
        }
        set
    }

    /// Distinct channel indices emitted at least once in retained snapshots
    /// attributed to `episode`. Same absence caveat as [`Self::observed_channels`].
    pub fn observed_channels_for_episode(&self, episode: Episode) -> BTreeSet<u16> {
        let mut set = BTreeSet::new();
        for obs in self.for_episode(episode) {
            for &(idx, _) in &obs.value.entries {
                set.insert(idx);
            }
        }
        set
    }
}

#[derive(Debug)]
pub(crate) struct State {
    out: AircraftTelemetry,
    header_recorder: Option<PlayerSlot>,
    current_local_player: Option<PlayerSlot>,
    used: usize,
    limit: usize,
    budget: Budget,
}

impl State {
    pub(crate) fn new(limit: usize, budget: Budget, header_recorder: Option<PlayerSlot>) -> Self {
        Self {
            out: AircraftTelemetry::default(),
            header_recorder,
            current_local_player: None,
            used: 0,
            limit,
            budget,
        }
    }

    pub(crate) fn lose(&mut self) {
        self.current_local_player = None;
    }

    pub(crate) fn set_local_player(&mut self, slot: PlayerSlot) {
        self.current_local_player = Some(slot);
    }

    pub(crate) fn local_player_slot(&self) -> Option<PlayerSlot> {
        self.current_local_player.or(self.header_recorder)
    }

    pub(crate) fn sample(
        &mut self,
        bank: ReplayFloatBank<'_>,
        episode: Option<Episode>,
        at: PacketProvenance,
    ) {
        if self.out.ended.is_some() || self.used >= self.limit {
            self.omit(at);
            return;
        }
        let extra = bank.len().saturating_mul(size_of::<(u16, f32)>());
        if extra > self.budget.left() {
            let _ = self.budget.take(extra);
            self.omit(at);
            return;
        }
        let entries: Box<[(u16, f32)]> = bank.entries().map(|e| (e.index, e.value)).collect();
        let sample = TelemetrySample { episode, entries };
        if self.budget.push(
            &mut self.out.samples,
            Observation::observed(sample, at),
            extra,
        ) {
            self.used += 1;
        } else {
            self.omit(at);
        }
    }

    pub(crate) fn error(&mut self) {
        self.out.decode_errors += 1;
    }

    pub(crate) fn finish(mut self, clock: &Clock) -> AircraftTelemetry {
        self.out.clock = clock.clone();
        self.out
    }

    fn omit(&mut self, at: PacketProvenance) {
        self.out.ended.get_or_insert(at);
        self.out.omitted += 1;
    }
}

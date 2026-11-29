use crate::osc::{Message, event_messages};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const MUTE_ADDRESS: &str = "/avatar/parameters/MuteSelf";
const MAX_PENDING: usize = 4096;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Change {
    Unknown,
    Unavailable {
        request_start_ns: i64,
    },
    State {
        muted: bool,
        snapshot: bool,
        request_start_ns: i64,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(muted: bool) -> Message {
        Message {
            address: MUTE_ADDRESS.into(),
            typetag: if muted { ",T" } else { ",F" }.into(),
            values: vec![json!(muted)],
        }
    }
    fn snapshot(muted: bool, at: i64, request: i64) -> Value {
        json!({"kind":"snapshot","receive_time_ns":at,"request_start_ns":request,"address":MUTE_ADDRESS,
            "body":json!({"FULL_PATH":MUTE_ADDRESS,"TYPE":if muted {"T"}else{"F"},"ACCESS":1,"VALUE":[muted]}).to_string()})
    }
    fn ns(frame: i64) -> i64 {
        frame * 1_000_000_000 / 48_000
    }

    #[test]
    fn future_toggles_are_applied_at_individual_sample_boundaries() -> Result<()> {
        let mut mute = VoiceMute::new(true);
        assert_eq!(
            mute.status(),
            json!({"enabled":true,"known":false,"muted":true})
        );
        mute.feed(&[message(false)], 0, false, 0)?;
        mute.feed(&[message(true)], ns(4), false, 0)?;
        mute.feed(&[message(false)], ns(7), false, 0)?;
        assert!(!mute.status()["known"].as_bool().unwrap());
        assert_eq!(
            mute.frame_mask(0, 10),
            vec![
                false, false, false, false, true, true, true, false, false, false
            ]
        );
        assert_eq!(
            mute.status(),
            json!({"enabled":true,"known":true,"muted":false})
        );
        mute.feed(&[message(true)], ns(13), false, 0)?;
        assert_eq!(mute.frame_mask(ns(10), 4), vec![false, false, false, true]);
        assert!(mute.frame_mask(100_000_000_000, 3).iter().all(|&m| m));
        Ok(())
    }

    #[test]
    fn stale_http_responses_cannot_override_udp_or_newer_snapshot() -> Result<()> {
        let mut mute = VoiceMute::new(true);
        mute.feed(&[message(true)], 100, false, 0)?;
        mute.event(&snapshot(false, 120, 90))?;
        mute.event(&snapshot(false, 130, 100))?;
        assert_eq!(mute.frame_mask(140, 1), vec![true]);
        mute.event(&snapshot(false, 150, 110))?;
        assert_eq!(mute.frame_mask(160, 1), vec![false]);
        mute.event(&snapshot(true, 170, 165))?;
        mute.event(&snapshot(false, 180, 155))?;
        assert_eq!(mute.frame_mask(190, 1), vec![true]);
        Ok(())
    }

    #[test]
    fn avatar_and_transport_resets_wait_for_fresh_snapshot() -> Result<()> {
        let mut mute = VoiceMute::new(true);
        mute.feed(&[message(false)], 0, false, 0)?;
        assert_eq!(mute.frame_mask(0, 1), vec![false]);
        mute.feed(
            &[Message {
                address: "/avatar/change".into(),
                typetag: ",s".into(),
                values: vec![json!("avatar-new")],
            }],
            100,
            false,
            0,
        )?;
        mute.feed(&[message(false)], 110, false, 0)?;
        mute.event(&snapshot(false, 120, 99))?;
        assert_eq!(mute.frame_mask(130, 1), vec![true]);
        assert_eq!(mute.status()["known"], false);
        mute.event(&snapshot(false, 150, 140))?;
        assert_eq!(mute.frame_mask(160, 1), vec![false]);
        mute.event(&json!({"kind":"mute_state_unknown","receive_time_ns":200}))?;
        mute.event(&snapshot(false, 220, 200))?;
        assert_eq!(mute.frame_mask(230, 1), vec![true]);
        mute.event(&snapshot(false, 250, 240))?;
        assert_eq!(mute.frame_mask(260, 1), vec![false]);
        Ok(())
    }

    #[test]
    fn malformed_non_boolean_and_unrelated_events_cannot_unmute() -> Result<()> {
        let mut mute = VoiceMute::new(true);
        for (typetag, value) in [
            (",i", json!(0)),
            (",f", json!(0.)),
            (",s", json!("false")),
            (",T", json!(false)),
        ] {
            mute.feed(
                &[Message {
                    address: MUTE_ADDRESS.into(),
                    typetag: typetag.into(),
                    values: vec![value],
                }],
                0,
                false,
                0,
            )?;
        }
        mute.event(&json!({"kind":"udp","receive_time_ns":0,"datagram_base64":"invalid"}))?;
        mute.event(&json!({"kind":"mute_state_unknown"}))?;
        let mut bad = snapshot(false, 1, 0);
        bad["body"] =
            json!(json!({"FULL_PATH":MUTE_ADDRESS,"TYPE":"i","ACCESS":1,"VALUE":[0]}).to_string());
        mute.event(&bad)?;
        let mut bad_request = snapshot(false, 2, 0);
        bad_request["request_start_ns"] = json!("0");
        mute.event(&bad_request)?;
        let impossible_request = snapshot(false, 3, 4);
        mute.event(&impossible_request)?;
        assert_eq!(mute.frame_mask(10, 1), vec![true]);
        assert_eq!(mute.status()["known"], false);
        mute.event(&snapshot(false, 20, 11))?;
        assert_eq!(mute.frame_mask(30, 1), vec![false]);
        Ok(())
    }

    #[test]
    fn checkpoint_preserves_pending_and_receipt_priority_but_not_configuration() -> Result<()> {
        let mut mute = VoiceMute::new(true);
        mute.feed(&[message(false)], 0, false, 0)?;
        mute.feed(&[message(true)], ns(4), false, 0)?;
        mute.event(&snapshot(false, ns(8), ns(3)))?;
        mute.event(&snapshot(false, ns(9), ns(5)))?;
        assert_eq!(
            mute.frame_mask(0, 6),
            vec![false, false, false, false, true, true]
        );
        let state = mute.checkpoint();
        let mut restored = VoiceMute::new(true);
        restored.restore(&state)?;
        assert_eq!(mute.frame_mask(ns(6), 6), restored.frame_mask(ns(6), 6));
        assert_eq!(mute.status(), restored.status());
        let mut disabled = VoiceMute::new(false);
        disabled.restore(&state)?;
        assert_eq!(disabled.frame_mask(ns(6), 6), vec![false; 6]);
        assert_eq!(disabled.status()["muted"], false);
        assert_eq!(disabled.status()["enabled"], false);
        Ok(())
    }

    fn unavailable(at: i64, request: i64) -> Value {
        json!({"kind":"snapshot_error","receive_time_ns":at,"request_start_ns":request,"address":MUTE_ADDRESS,"error":"HTTP 404"})
    }

    #[test]
    fn fresh_http_failure_mutes_but_valid_udp_can_recover() -> Result<()> {
        let mut mute = VoiceMute::new(true);
        mute.feed(&[message(false)], 0, false, 0)?;
        assert_eq!(mute.frame_mask(0, 1), vec![false]);
        mute.event(&unavailable(20, 10))?;
        let state = mute.checkpoint();
        let mut restored = VoiceMute::new(true);
        restored.restore(&state)?;
        assert_eq!(restored.frame_mask(20, 1), vec![true]);
        assert_eq!(mute.frame_mask(20, 1), vec![true]);
        assert_eq!(mute.status()["known"], false);
        mute.feed(&[message(false)], 30, false, 0)?;
        assert_eq!(mute.frame_mask(30, 1), vec![false]);
        assert_eq!(mute.status()["known"], true);
        Ok(())
    }

    #[test]
    fn stale_http_failures_cannot_displace_new_udp_or_snapshot() -> Result<()> {
        let mut mute = VoiceMute::new(true);
        mute.event(&snapshot(false, 20, 10))?;
        mute.event(&unavailable(30, 10))?;
        assert_eq!(mute.frame_mask(30, 1), vec![false]);
        mute.feed(&[message(false)], 40, false, 0)?;
        mute.event(&unavailable(50, 39))?;
        mute.event(&unavailable(60, 40))?;
        assert_eq!(mute.frame_mask(60, 1), vec![false]);
        let mut invalid = snapshot(false, 70, 39);
        invalid["body"] = json!("not JSON");
        mute.event(&invalid)?;
        assert_eq!(mute.frame_mask(70, 1), vec![false]);
        mute.event(&unavailable(80, 71))?;
        assert_eq!(mute.frame_mask(80, 1), vec![true]);
        Ok(())
    }

    #[test]
    fn invalid_mute_body_fails_closed_without_affecting_unrelated_records() -> Result<()> {
        let mut mute = VoiceMute::new(true);
        mute.feed(&[message(false)], 0, false, 0)?;
        assert_eq!(mute.frame_mask(0, 1), vec![false]);
        let mut bad = snapshot(false, 20, 10);
        bad["body"] = json!(
            json!({"FULL_PATH":MUTE_ADDRESS,"TYPE":"T","ACCESS":1,"VALUE":["false"]}).to_string()
        );
        mute.event(&bad)?;
        assert_eq!(mute.frame_mask(20, 1), vec![true]);
        mute.event(&snapshot(false, 30, 21))?;
        assert_eq!(mute.frame_mask(30, 1), vec![false]);
        let mut unrelated = unavailable(40, 31);
        unrelated["address"] = json!("/avatar/parameters/AFK");
        mute.event(&unrelated)?;
        let mut unknown_request = unavailable(41, 32);
        unknown_request["request_start_ns"] = json!("32");
        mute.event(&unknown_request)?;
        mute.event(&unavailable(42, 43))?;
        mute.event(&json!({"kind":"udp","receive_time_ns":43,"datagram_base64":"invalid"}))?;
        assert_eq!(mute.frame_mask(50, 1), vec![false]);
        Ok(())
    }

    #[test]
    fn http_failure_does_not_weaken_avatar_or_peer_snapshot_requirement() -> Result<()> {
        let mut mute = VoiceMute::new(true);
        mute.feed(&[message(false)], 0, false, 0)?;
        mute.event(&json!({"kind":"mute_state_unknown","receive_time_ns":20}))?;
        mute.event(&unavailable(40, 30))?;
        mute.feed(&[message(false)], 50, false, 0)?;
        assert_eq!(mute.frame_mask(50, 1), vec![true]);
        assert_eq!(mute.status()["known"], false);
        mute.event(&snapshot(false, 70, 60))?;
        assert_eq!(mute.frame_mask(70, 1), vec![false]);
        Ok(())
    }

    #[test]
    fn timeline_and_checkpoint_have_finite_capacity() -> Result<()> {
        let mut mute = VoiceMute::new(true);
        for at in 0..MAX_PENDING as i64 {
            mute.feed(&[message(true)], at, false, 0)?;
        }
        assert!(
            mute.feed(&[message(false)], MAX_PENDING as i64, false, 0)
                .is_err()
        );
        let mut state = mute.checkpoint();
        let pending = state["pending"].as_array_mut().unwrap();
        pending.push(pending[0].clone());
        assert!(VoiceMute::new(true).restore(&state).is_err());
        assert_eq!(mute.frame_mask(0, 1), vec![true]);
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Pending {
    effective_time_ns: i64,
    received_time_ns: i64,
    change: Change,
}

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    kind: String,
    schema_version: u32,
    enabled: bool,
    known: bool,
    muted: bool,
    awaiting_snapshot: bool,
    last_authoritative_ns: Option<i64>,
    last_snapshot_request_ns: Option<i64>,
    last_evaluated_ns: Option<i64>,
    pending: Vec<Pending>,
}

/// VRChat's local microphone mute on the 48 kHz source-capture timeline.
/// Silence is retained until a valid value is known; absence of UDP traffic
/// never releases mute. Saved pending events make raw and processed replay agree.
pub struct VoiceMute {
    enabled: bool,
    known: bool,
    muted: bool,
    awaiting_snapshot: bool,
    last_authoritative_ns: Option<i64>,
    last_snapshot_request_ns: Option<i64>,
    last_evaluated_ns: Option<i64>,
    pending: BTreeMap<(i64, u64), Pending>,
    sequence: u64,
}

impl VoiceMute {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            known: false,
            muted: true,
            awaiting_snapshot: false,
            last_authoritative_ns: None,
            last_snapshot_request_ns: None,
            last_evaluated_ns: None,
            pending: BTreeMap::new(),
            sequence: 0,
        }
    }

    fn enqueue(&mut self, at: i64, change: Change) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        ensure!(
            self.pending.len() < MAX_PENDING,
            "VRChat mute timeline exceeded bounds"
        );
        let effective = self
            .last_evaluated_ns
            .map_or(at, |last| at.max(last.saturating_add(1)));
        self.pending.insert(
            (effective, self.sequence),
            Pending {
                effective_time_ns: effective,
                received_time_ns: at,
                change,
            },
        );
        self.sequence = self.sequence.wrapping_add(1);
        Ok(())
    }

    fn unavailable(&mut self, row: &Value, at: i64) -> Result<()> {
        if row["address"] == MUTE_ADDRESS {
            if let Some(request_start_ns) = row["request_start_ns"]
                .as_i64()
                .filter(|&start| start <= at)
            {
                self.enqueue(at, Change::Unavailable { request_start_ns })?;
            }
        }
        Ok(())
    }

    /// Unrelated records and malformed UDP have no effect. Invalid MuteSelf
    /// HTTP responses fail closed when their request timestamp is valid.
    pub fn event(&mut self, row: &Value) -> Result<()> {
        let Some(at) = row["receive_time_ns"].as_i64() else {
            return Ok(());
        };
        if row["kind"] == "mute_state_unknown" {
            return self.enqueue(at, Change::Unknown);
        }
        if row["kind"] == "snapshot_error" {
            return self.unavailable(row, at);
        }
        let Ok(messages) = event_messages(row) else {
            return if row["kind"] == "snapshot" {
                self.unavailable(row, at)
            } else {
                Ok(())
            };
        };
        self.feed(
            &messages,
            at,
            row["kind"] == "snapshot",
            row["request_start_ns"].as_i64().unwrap_or(0),
        )
    }

    pub fn feed(
        &mut self,
        messages: &[Message],
        at: i64,
        snapshot: bool,
        request_start: i64,
    ) -> Result<()> {
        for message in messages {
            if !snapshot
                && message.address == "/avatar/change"
                && message.typetag == ",s"
                && message.values.len() == 1
                && message.values[0].is_string()
            {
                self.enqueue(at, Change::Unknown)?;
                continue;
            }
            if message.address != MUTE_ADDRESS || message.values.len() != 1 {
                continue;
            }
            let muted = match (message.typetag.as_str(), message.values[0].as_bool()) {
                (",T", Some(true)) => true,
                (",F", Some(false)) => false,
                _ => continue,
            };
            if snapshot && request_start > at {
                continue;
            }
            self.enqueue(
                at,
                Change::State {
                    muted,
                    snapshot,
                    request_start_ns: request_start,
                },
            )?;
        }
        Ok(())
    }

    fn apply(&mut self, pending: Pending) {
        let at = pending.received_time_ns;
        match pending.change {
            Change::Unknown => {
                if self.last_authoritative_ns.is_some_and(|last| last > at) {
                    return;
                }
                self.known = false;
                self.muted = true;
                self.awaiting_snapshot = true;
                self.last_authoritative_ns = Some(at);
            }
            Change::Unavailable { request_start_ns } => {
                if self
                    .last_authoritative_ns
                    .is_some_and(|last| last >= request_start_ns)
                    || self
                        .last_snapshot_request_ns
                        .is_some_and(|last| last >= request_start_ns)
                {
                    return;
                }
                self.known = false;
                self.muted = true;
                // A same-peer HTTP failure permits valid UDP recovery. Keep
                // the stronger fresh-snapshot requirement of avatar/peer resets.
                self.last_authoritative_ns = Some(at);
            }
            Change::State {
                muted,
                snapshot,
                request_start_ns,
            } => {
                if snapshot {
                    // HTTP VALUE was sampled after request_start. UDP or an
                    // avatar/discovery reset at or after it always wins.
                    if self
                        .last_authoritative_ns
                        .is_some_and(|last| last >= request_start_ns)
                        || self
                            .last_snapshot_request_ns
                            .is_some_and(|last| last >= request_start_ns)
                    {
                        return;
                    }
                    self.last_snapshot_request_ns = Some(request_start_ns);
                    self.awaiting_snapshot = false;
                } else {
                    if self.last_authoritative_ns.is_some_and(|last| last > at) {
                        return;
                    }
                    self.last_authoritative_ns = Some(at);
                    if self.awaiting_snapshot {
                        return;
                    }
                }
                self.known = true;
                self.muted = muted;
            }
        }
    }

    pub fn frame_mask(&mut self, start_ns: i64, frames: usize) -> Vec<bool> {
        if !self.enabled {
            return vec![false; frames];
        }
        let mut mask = Vec::with_capacity(frames);
        for frame in 0..frames {
            let at = (start_ns as i128 + frame as i128 * 1_000_000_000 / 48_000)
                .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
            while self
                .pending
                .first_key_value()
                .is_some_and(|(key, _)| key.0 <= at)
            {
                let (_, pending) = self.pending.pop_first().unwrap();
                self.apply(pending);
            }
            self.last_evaluated_ns = Some(self.last_evaluated_ns.map_or(at, |last| last.max(at)));
            mask.push(!self.known || self.muted);
        }
        mask
    }

    pub fn status(&self) -> Value {
        json!({"enabled":self.enabled,"known":self.known,"muted":self.enabled && (!self.known || self.muted)})
    }

    pub fn checkpoint(&self) -> Value {
        serde_json::to_value(Checkpoint {
            kind: "vrchat_voice_mute_checkpoint".into(),
            schema_version: 1,
            enabled: self.enabled,
            known: self.known,
            muted: self.muted,
            awaiting_snapshot: self.awaiting_snapshot,
            last_authoritative_ns: self.last_authoritative_ns,
            last_snapshot_request_ns: self.last_snapshot_request_ns,
            last_evaluated_ns: self.last_evaluated_ns,
            pending: self.pending.values().cloned().collect(),
        })
        .expect("Finite mute checkpoint")
    }

    pub fn restore(&mut self, value: &Value) -> Result<()> {
        let restored: Checkpoint =
            serde_json::from_value(value.clone()).context("Invalid mute checkpoint")?;
        ensure!(
            restored.kind == "vrchat_voice_mute_checkpoint" && restored.schema_version == 1,
            "Unsupported mute checkpoint"
        );
        ensure!(
            restored.pending.len() <= MAX_PENDING,
            "Mute checkpoint events exceed bounds"
        );
        ensure!(
            !restored.awaiting_snapshot || !restored.known,
            "Invalid mute checkpoint state"
        );
        for pending in &restored.pending {
            ensure!(
                pending.effective_time_ns >= pending.received_time_ns,
                "Invalid mute event time"
            );
            ensure!(
                restored
                    .last_evaluated_ns
                    .is_none_or(|last| pending.effective_time_ns > last),
                "Mute checkpoint contains evaluated events"
            );
            let request = match pending.change {
                Change::State {
                    snapshot: true,
                    request_start_ns,
                    ..
                }
                | Change::Unavailable { request_start_ns } => Some(request_start_ns),
                _ => None,
            };
            if let Some(request_start_ns) = request {
                ensure!(
                    request_start_ns <= pending.received_time_ns,
                    "Invalid mute snapshot time"
                );
            }
        }
        self.known = restored.known;
        self.muted = restored.muted;
        self.awaiting_snapshot = restored.awaiting_snapshot;
        self.last_authoritative_ns = restored.last_authoritative_ns;
        self.last_snapshot_request_ns = restored.last_snapshot_request_ns;
        self.last_evaluated_ns = restored.last_evaluated_ns;
        self.pending.clear();
        self.sequence = 0;
        if self.enabled {
            for pending in restored.pending {
                self.pending
                    .insert((pending.effective_time_ns, self.sequence), pending);
                self.sequence += 1;
            }
        }
        Ok(())
    }
}

#[cfg(any(target_os = "linux", test))]
use glam::{Quat, Vec3};
#[cfg(any(target_os = "linux", test))]
use std::time::Instant;
use vsm_ui::egui::{Event, Modifiers, PointerButton, Pos2, Vec2};

#[derive(Clone, Copy)]
#[cfg(any(target_os = "linux", test))]
struct AimSample {
    position: Vec2,
    velocity: Vec2,
    time: Instant,
}

/// A light 2D One Euro filter. Both axes share a cutoff, in panel-width units,
/// so diagonal aim follows the same path and resolution does not change tuning.
#[derive(Default)]
#[cfg(any(target_os = "linux", test))]
struct AimFilter {
    sample: Option<AimSample>,
}
#[cfg(any(target_os = "linux", test))]
impl AimFilter {
    const MIN_CUTOFF_HZ: f32 = 20.;
    const SPEED_COEFFICIENT: f32 = 20.;
    const VELOCITY_CUTOFF_HZ: f32 = 1.;

    fn reset(&mut self) {
        self.sample = None;
    }
    fn alpha(cutoff_hz: f32, dt: f32) -> f32 {
        let scale = std::f32::consts::TAU * cutoff_hz * dt;
        scale / (1. + scale)
    }
    fn update(&mut self, position: Option<Pos2>, now: Instant) -> Option<Pos2> {
        let Some(position) = position.filter(|pos| pos.is_finite()) else {
            self.reset();
            return None;
        };
        let raw = position.to_vec2() / crate::WIDTH as f32;
        let mut next = AimSample {
            position: raw,
            velocity: Vec2::ZERO,
            time: now,
        };
        if let Some(previous) = self.sample
            && let Some(dt) = now.checked_duration_since(previous.time)
            // Seed immediately after a pause or an unusable timestamp.
            && (0.0001..=0.1).contains(&dt.as_secs_f32())
        {
            let dt = dt.as_secs_f32();
            let velocity = (raw - previous.position) / dt;
            next.velocity = previous.velocity
                + (velocity - previous.velocity) * Self::alpha(Self::VELOCITY_CUTOFF_HZ, dt);
            let cutoff = Self::MIN_CUTOFF_HZ + Self::SPEED_COEFFICIENT * next.velocity.length();
            next.position = previous.position + (raw - previous.position) * Self::alpha(cutoff, dt);
        }
        let result = if next.position == raw {
            position
        } else {
            (next.position * crate::WIDTH as f32).to_pos2()
        };
        self.sample = Some(next);
        Some(result)
    }
}

#[derive(Clone, Copy, Debug)]
#[cfg(any(target_os = "linux", test))]
pub(crate) struct PanelPose {
    pub position: Vec3,
    pub orientation: Quat,
}
#[cfg(any(target_os = "linux", test))]
impl PanelPose {
    #[cfg(target_os = "linux")]
    fn relative_to(self, parent: Self) -> Self {
        let inverse = parent.orientation.inverse();
        Self {
            position: inverse * (self.position - parent.position),
            orientation: inverse * self.orientation,
        }
    }
    #[cfg(target_os = "linux")]
    fn transformed_by(self, parent: Self) -> Self {
        Self {
            position: parent.position + parent.orientation * self.position,
            orientation: parent.orientation * self.orientation,
        }
    }
    pub fn in_front(position: Vec3, orientation: Quat) -> Self {
        let forward = orientation * Vec3::NEG_Z;
        let yaw = (-forward.x).atan2(-forward.z);
        let orientation = Quat::from_rotation_y(yaw);
        Self {
            position: position + orientation * Vec3::new(0., 0., -1.2),
            orientation,
        }
    }
    pub fn surface_pose(self) -> Self {
        // The anchor remains at the body's centre while the texture grows down.
        Self {
            position: self.position
                + self.orientation
                    * Vec3::new(
                        0.,
                        -((crate::FLOATING_HEIGHT - crate::HEIGHT) as f32)
                            / (2. * crate::WIDTH as f32),
                        0.,
                    ),
            orientation: self.orientation,
        }
    }
    pub fn hit(self, origin: Vec3, direction: Vec3) -> Option<Pos2> {
        let inverse = self.orientation.inverse();
        let origin = inverse * (origin - self.position);
        let direction = inverse * direction;
        if !origin.is_finite() || !direction.is_finite() || direction.z >= -0.0001 {
            return None;
        }
        let distance = -origin.z / direction.z;
        if !(0.0..=5.0).contains(&distance) {
            return None;
        }
        let point = origin + direction * distance;
        let pixel = Pos2::new(
            (point.x + 0.5) * crate::WIDTH as f32,
            crate::HEIGHT as f32 / 2. - point.y * crate::WIDTH as f32,
        );
        if !(0.0..=crate::WIDTH as f32).contains(&pixel.x)
            || !(0.0..=crate::FLOATING_HEIGHT as f32).contains(&pixel.y)
        {
            return None;
        }
        Some(pixel)
    }
}

/// Digital clicks and analogue triggers are separate OpenXR actions. Hysteresis
/// keeps a partly held trigger from repeatedly pressing and releasing a control.
#[derive(Default)]
#[cfg(target_os = "linux")]
pub(crate) struct Button {
    down: bool,
}
#[cfg(target_os = "linux")]
impl Button {
    pub fn update(&mut self, digital: Option<bool>, analogue: Option<f32>) -> bool {
        let threshold = if self.down { 0.35 } else { 0.55 };
        self.down = digital == Some(true)
            || analogue.is_some_and(|value| value.is_finite() && value >= threshold);
        self.down
    }
}

#[derive(Clone, Copy, Default)]
#[cfg(target_os = "linux")]
pub(crate) struct Controller {
    pub aim: Option<PanelPose>,
    pub grip: Option<PanelPose>,
    pub click: bool,
    pub grab: bool,
    pub scroll: f32,
}
#[derive(Clone, Copy)]
#[cfg(target_os = "linux")]
struct Grab {
    hand: usize,
    trigger: bool,
    offset: PanelPose,
}
#[cfg(target_os = "linux")]
pub(crate) struct Interaction {
    active: usize,
    grab: Option<Grab>,
    previous: [[bool; 2]; 2],
    blocked: [bool; 2],
    aim: AimFilter,
    aim_in_footer: bool,
}
#[cfg(target_os = "linux")]
impl Default for Interaction {
    fn default() -> Self {
        Self {
            active: 1,
            grab: None,
            previous: [[false; 2]; 2],
            blocked: [true; 2],
            aim: Default::default(),
            aim_in_footer: false,
        }
    }
}
#[derive(Default)]
#[cfg(target_os = "linux")]
pub(crate) struct PointerState {
    pub position: Option<Pos2>,
    pub pressed: bool,
    pub scroll: f32,
}
#[cfg(target_os = "linux")]
impl Interaction {
    pub fn cancel(&mut self) {
        self.grab = None;
        self.blocked = [true; 2];
        self.aim.reset();
        self.aim_in_footer = false;
    }
    pub fn moving(&self) -> bool {
        self.grab.is_some()
    }
    fn filter_aim(&mut self, position: Option<Pos2>, now: Instant) -> Option<Pos2> {
        let in_footer = position.is_some_and(|pos| pos.y > crate::HEIGHT as f32);
        if in_footer != self.aim_in_footer {
            // Do not interpolate through the transparent gap below the body.
            self.aim.reset();
            self.aim_in_footer = in_footer;
        }
        self.aim.update(position, now)
    }
    pub fn update(
        &mut self,
        panel: &mut PanelPose,
        hands: [Controller; 2],
        handle: Option<vsm_ui::egui::Rect>,
    ) -> PointerState {
        self.update_at(panel, hands, handle, Instant::now())
    }
    fn update_at(
        &mut self,
        panel: &mut PanelPose,
        hands: [Controller; 2],
        handle: Option<vsm_ui::egui::Rect>,
        now: Instant,
    ) -> PointerState {
        let mut rising = [[false; 2]; 2];
        for (i, hand) in hands.iter().enumerate() {
            if !hand.click && !hand.grab {
                self.blocked[i] = false;
            }
            let buttons = [hand.click, hand.grab];
            for (j, pressed) in buttons.into_iter().enumerate() {
                rising[i][j] = pressed && !self.previous[i][j] && !self.blocked[i];
            }
            self.previous[i] = buttons;
        }
        if let Some(grab) = self.grab {
            self.aim.reset();
            let hand = hands[grab.hand];
            let held = if grab.trigger { hand.click } else { hand.grab };
            if let Some(grip) = hand.grip.filter(|_| held) {
                *panel = grab.offset.transformed_by(grip);
            } else {
                self.grab = None;
                // A lost hand must return to neutral before it can grab again.
                self.blocked[grab.hand] = true;
            }
            return PointerState::default();
        }
        let raw_hits = hands.map(|hand| {
            hand.aim
                .and_then(|aim| panel.hit(aim.position, aim.orientation * Vec3::NEG_Z))
                .filter(|pos| {
                    pos.y <= crate::HEIGHT as f32 || handle.is_some_and(|rect| rect.contains(*pos))
                })
        });
        let mut hits = raw_hits;
        hits[self.active] = self.filter_aim(raw_hits[self.active], now);
        for i in [self.active, 1 - self.active] {
            let trigger = rising[i][0]
                && hits[i].is_some_and(|pos| handle.is_some_and(|rect| rect.contains(pos)));
            if (rising[i][1] || trigger)
                && hits[i].is_some()
                && let Some(grip) = hands[i].grip
            {
                self.active = i;
                self.aim.reset();
                self.grab = Some(Grab {
                    hand: i,
                    trigger,
                    offset: panel.relative_to(grip),
                });
                return PointerState::default();
            }
        }
        let other = 1 - self.active;
        if hits[other].is_some()
            && ((rising[other][0] || rising[other][1]) || hits[self.active].is_none())
            && !hands[self.active].click
        {
            self.active = other;
            self.aim.reset();
            hits[other] = self.filter_aim(raw_hits[other], now);
        }
        let hand = hands[self.active];
        PointerState {
            position: hits[self.active],
            pressed: hand.click && !self.blocked[self.active],
            scroll: hand.scroll,
        }
    }
}

#[derive(Default)]
pub(crate) struct Pointer {
    down: bool,
    present: bool,
    wait_for_release: bool,
}
impl Pointer {
    pub fn update(&mut self, position: Option<Pos2>, pressed: bool, scroll: f32) -> Vec<Event> {
        let mut events = Vec::new();
        if let Some(pos) = position {
            if !pressed {
                self.wait_for_release = false;
            }
            let pressed = pressed && !self.wait_for_release;
            events.push(Event::PointerMoved(pos));
            if pressed != self.down {
                events.push(Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                });
            }
            if scroll.abs() > 0.1 {
                events.push(Event::MouseWheel {
                    unit: vsm_ui::egui::MouseWheelUnit::Point,
                    delta: Vec2::new(0., scroll),
                    modifiers: Modifiers::NONE,
                    phase: vsm_ui::egui::TouchPhase::Move,
                });
            }
            self.down = pressed;
            self.present = true;
        } else {
            if self.down {
                // Tracking loss or hiding must cancel a drag, never click its
                // last hovered control when the synthetic button is released.
                let pos = Pos2::new(-1000., -1000.);
                events.push(Event::PointerMoved(pos));
                events.push(Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                });
            }
            if self.present {
                events.push(Event::PointerGone);
            }
            self.down = false;
            self.present = false;
            self.wait_for_release = true;
        }
        events
    }
}

#[derive(Clone, Copy)]
struct CapturedClick {
    id: vsm_ui::egui::Id,
    origin: Pos2,
    cancelled: bool,
}

/// Keep controller jitter inside a button from becoming a mouse drag. The raw
/// incoming aim still drives the displayed cursor; leaving the original button cancels
/// the click until the physical trigger is released. Sliders pass through.
#[derive(Default)]
pub(crate) struct ClickCapture {
    click: Option<CapturedClick>,
    pub position: Option<Pos2>,
}
impl ClickCapture {
    fn cancel(&mut self, events: &mut Vec<Event>) {
        if let Some(click) = &mut self.click
            && !click.cancelled
        {
            click.cancelled = true;
            // Preserve egui's movement-based cancellation on a release outside
            // the UI, including tracking loss and a disappearing/disabled button.
            let pos = Pos2::new(-1000., -1000.);
            events.push(Event::PointerMoved(pos));
            events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            });
            events.push(Event::PointerGone);
        }
    }
    fn contains(&self, pos: Pos2, targets: &[(vsm_ui::egui::Id, vsm_ui::egui::Rect)]) -> bool {
        self.click.is_some_and(|click| {
            targets
                .iter()
                .any(|(id, rect)| *id == click.id && rect.contains(pos))
        })
    }
    pub fn filter(
        &mut self,
        events: Vec<Event>,
        targets: &[(vsm_ui::egui::Id, vsm_ui::egui::Rect)],
    ) -> Vec<Event> {
        let mut output = Vec::with_capacity(events.len());
        if self.click.is_some() && !self.position.is_some_and(|pos| self.contains(pos, targets)) {
            self.cancel(&mut output);
        }
        for event in events {
            match event {
                Event::PointerMoved(pos) => {
                    self.position = Some(pos);
                    if let Some(click) = self.click {
                        if click.cancelled {
                            output.push(Event::PointerMoved(pos));
                        } else if self.contains(pos, targets) {
                            output.push(Event::PointerMoved(click.origin));
                        } else {
                            self.cancel(&mut output);
                        }
                    } else {
                        output.push(Event::PointerMoved(pos));
                    }
                }
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers,
                } => {
                    self.position = Some(pos);
                    if pressed {
                        self.click =
                            targets
                                .iter()
                                .find(|(_, rect)| rect.contains(pos))
                                .map(|(id, _)| CapturedClick {
                                    id: *id,
                                    origin: pos,
                                    cancelled: false,
                                });
                        output.push(event);
                    } else if let Some(click) = self.click {
                        if !click.cancelled {
                            if self.contains(pos, targets) {
                                output.push(Event::PointerButton {
                                    pos: click.origin,
                                    button: PointerButton::Primary,
                                    pressed: false,
                                    modifiers,
                                });
                            } else {
                                self.cancel(&mut output);
                            }
                        }
                        self.click = None;
                    } else {
                        output.push(event);
                    }
                }
                Event::PointerGone | Event::WindowFocused(false) => {
                    self.cancel(&mut output);
                    self.click = None;
                    self.position = None;
                    output.push(event);
                }
                _ => output.push(event),
            }
        }
        output
    }
}

#[derive(Default)]
#[cfg(any(target_os = "linux", test))]
pub(crate) struct DoubleTap {
    down: bool,
    first: Option<f64>,
}
#[cfg(any(target_os = "linux", test))]
impl DoubleTap {
    pub fn update(&mut self, active: bool, pressed: bool, now: f64, interval_ms: u32) -> bool {
        if !active {
            self.down = false;
            self.first = None;
            return false;
        }
        let rising = pressed && !self.down;
        self.down = pressed;
        if !rising {
            return false;
        }
        if self
            .first
            .take()
            .is_some_and(|first| (0.04..=f64::from(interval_ms) / 1000.).contains(&(now - first)))
        {
            return true;
        }
        self.first = Some(now);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn expanded_surface_preserves_body_position_and_maps_the_outside_bar() {
        let mut panel = PanelPose::in_front(Vec3::new(1., 1.7, 2.), Quat::from_rotation_y(0.4));
        panel.orientation *= Quat::from_rotation_x(0.3);
        let surface = panel.surface_pose();
        for pixel in [
            Pos2::new(20., 20.),
            Pos2::new(640., 400.),
            crate::move_handle_rect().center(),
            Pos2::new(1260., crate::FLOATING_HEIGHT as f32 - 10.),
        ] {
            let world = panel.position
                + panel.orientation
                    * Vec3::new(
                        pixel.x / crate::WIDTH as f32 - 0.5,
                        (crate::HEIGHT as f32 / 2. - pixel.y) / crate::WIDTH as f32,
                        0.,
                    );
            let forward = panel.orientation * Vec3::Z;
            let hit = panel.hit(world + forward, -forward).unwrap();
            assert!(
                (hit - pixel).length() < 0.002,
                "Ray hit {hit:?} differs from {pixel:?}"
            );
            let local = surface.orientation.inverse() * (world - surface.position);
            let rendered = Pos2::new(
                (local.x + 0.5) * crate::WIDTH as f32,
                (0.5 - local.y / (crate::FLOATING_HEIGHT as f32 / crate::WIDTH as f32))
                    * crate::FLOATING_HEIGHT as f32,
            );
            assert!(
                (rendered - pixel).length() < 0.002,
                "Submitted texture and hit-test coordinates must agree"
            );
        }
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn outside_bar_can_be_picked_and_transparent_footer_background_is_ignored() {
        let mut interaction = Interaction::default();
        let mut panel = PanelPose::in_front(Vec3::ZERO, Quat::IDENTITY);
        let origin = Instant::now();
        let handle = crate::move_handle_rect();
        assert!(handle.top() > crate::HEIGHT as f32);
        interaction.update_at(
            &mut panel,
            [Controller::default(), pointing_at(Pos2::new(640., 760.))],
            Some(handle),
            origin,
        );
        let mut hand = pointing_at(handle.center());
        let pointer = interaction.update_at(
            &mut panel,
            [Controller::default(), hand],
            Some(handle),
            origin + Duration::from_millis(11),
        );
        assert!(
            (pointer.position.unwrap() - handle.center()).length() < 0.001,
            "The aim must not glide through the transparent gap"
        );
        hand.click = true;
        interaction.update_at(
            &mut panel,
            [Controller::default(), hand],
            Some(handle),
            origin + Duration::from_millis(22),
        );
        assert!(
            interaction.moving(),
            "A trigger on the bar outside the body must grab the panel"
        );
        hand.click = false;
        interaction.update_at(
            &mut panel,
            [Controller::default(), hand],
            Some(handle),
            origin + Duration::from_millis(33),
        );
        let blank = Pos2::new(100., handle.center().y);
        let mut hand = pointing_at(blank);
        interaction.update_at(
            &mut panel,
            [Controller::default(), hand],
            Some(handle),
            origin + Duration::from_millis(44),
        );
        hand.grab = true;
        let pointer = interaction.update_at(
            &mut panel,
            [Controller::default(), hand],
            Some(handle),
            origin + Duration::from_millis(55),
        );
        assert!(pointer.position.is_none());
        assert!(
            !interaction.moving(),
            "Invisible footer background must not be grabbable"
        );
    }
    #[test]
    fn light_one_euro_reduces_jitter_and_tracks_a_step_without_overshoot() {
        let origin = Instant::now();
        let center = Pos2::new(640., 400.);
        for rate in [30., 72., 90., 120.] {
            let mut filter = AimFilter::default();
            assert_eq!(filter.update(Some(center), origin), Some(center));
            let mut raw_energy = 0.;
            let mut filtered_energy = 0.;
            for frame in 1..=240 {
                let sign = if frame % 2 == 0 { 1. } else { -1. };
                let raw = center + Vec2::new(2., 1.) * sign;
                let time = origin + Duration::from_secs_f64(frame as f64 / rate);
                let smoothed = filter.update(Some(raw), time).unwrap();
                if frame > 120 {
                    raw_energy += raw.distance_sq(center);
                    filtered_energy += smoothed.distance_sq(center);
                }
            }
            let ratio = (filtered_energy / raw_energy).sqrt();
            assert!(
                (0.1..0.8).contains(&ratio),
                "Jitter amplitude ratio at {rate} Hz: {ratio}"
            );
            let target = center + Vec2::new(300., 150.);
            let frames = (rate * 0.05).ceil() as u32;
            let mut remaining = 0.;
            for frame in 1..=frames {
                let time = origin + Duration::from_secs_f64((240 + frame) as f64 / rate);
                let point = filter.update(Some(target), time).unwrap();
                assert!((center.x..=target.x).contains(&point.x));
                assert!((center.y..=target.y).contains(&point.y));
                if frame == 1 {
                    assert!(
                        point.x > center.x + 150.,
                        "The first sample must follow most of the movement"
                    );
                }
                remaining = point.distance(target);
            }
            assert!(
                remaining < 3.,
                "Step still trails by {remaining} px at {rate} Hz"
            );
            eprintln!(
                "Light aim at {rate} Hz: stationary jitter {:.0}% of input; step residual {:.3} px",
                ratio * 100.,
                remaining
            );
        }
    }
    #[test]
    fn light_one_euro_keeps_fast_diagonal_motion_responsive() {
        let origin = Instant::now();
        let mut filter = AimFilter::default();
        let start = Pos2::new(100., 100.);
        filter.update(Some(start), origin);
        let velocity = Vec2::new(900., 450.);
        let mut lag = 0.;
        for frame in 1..=90 {
            let elapsed = frame as f32 / 90.;
            let raw = start + velocity * elapsed;
            let time = origin + Duration::from_secs_f64(frame as f64 / 90.);
            let point = filter.update(Some(raw), time).unwrap();
            assert!(((point.x - start.x) * 0.5 - (point.y - start.y)).abs() < 0.001);
            if frame > 45 {
                lag += raw.distance(point) / velocity.length();
            }
        }
        let mean_lag = lag / 45.;
        assert!(
            mean_lag < 0.008,
            "Fast-motion delay is {mean_lag:.4} seconds"
        );
        eprintln!(
            "Light aim fast-motion mean delay: {:.2} ms",
            mean_lag * 1000.
        );
    }
    #[test]
    fn light_one_euro_reseeds_after_loss_invalid_input_or_a_pause() {
        let origin = Instant::now();
        let mut filter = AimFilter::default();
        let first = Pos2::new(100., 100.);
        let next = Pos2::new(600., 500.);
        filter.update(Some(first), origin);
        assert_ne!(
            filter.update(Some(next), origin + Duration::from_millis(11)),
            Some(next)
        );
        assert_eq!(
            filter.update(None, origin + Duration::from_millis(22)),
            None
        );
        assert_eq!(
            filter.update(Some(next), origin + Duration::from_millis(33)),
            Some(next)
        );
        assert_eq!(
            filter.update(
                Some(Pos2::new(f32::NAN, 0.)),
                origin + Duration::from_millis(44)
            ),
            None
        );
        assert_eq!(
            filter.update(Some(first), origin + Duration::from_millis(55)),
            Some(first)
        );
        assert_eq!(
            filter.update(Some(next), origin + Duration::from_millis(300)),
            Some(next)
        );
        assert_eq!(
            filter.update(Some(first), origin + Duration::from_millis(300)),
            Some(first)
        );
        assert_eq!(filter.update(Some(next), origin), Some(next));
    }
    #[cfg(target_os = "linux")]
    fn pointing_at(pos: Pos2) -> Controller {
        let aim = PanelPose {
            position: Vec3::new(
                pos.x / crate::WIDTH as f32 - 0.5,
                (0.5 - pos.y / crate::HEIGHT as f32) * crate::HEIGHT as f32 / crate::WIDTH as f32,
                0.,
            ),
            orientation: Quat::IDENTITY,
        };
        Controller {
            aim: Some(aim),
            grip: Some(aim),
            ..Default::default()
        }
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn changing_hands_and_showing_again_seed_the_new_aim_without_a_trail() {
        let mut interaction = Interaction::default();
        let mut panel = PanelPose::in_front(Vec3::ZERO, Quat::IDENTITY);
        let origin = Instant::now();
        interaction.update_at(
            &mut panel,
            [Controller::default(), pointing_at(Pos2::new(640., 400.))],
            None,
            origin,
        );
        let moved = Pos2::new(790., 400.);
        let pointer = interaction.update_at(
            &mut panel,
            [Controller::default(), pointing_at(moved)],
            None,
            origin + Duration::from_millis(11),
        );
        assert!(pointer.position.unwrap().x < moved.x);
        let left = Pos2::new(200., 400.);
        let pointer = interaction.update_at(
            &mut panel,
            [pointing_at(left), Controller::default()],
            None,
            origin + Duration::from_millis(22),
        );
        assert!((pointer.position.unwrap() - left).length() < 0.001);
        interaction.cancel();
        let reappeared = Pos2::new(900., 400.);
        let pointer = interaction.update_at(
            &mut panel,
            [pointing_at(reappeared), Controller::default()],
            None,
            origin + Duration::from_millis(33),
        );
        assert!((pointer.position.unwrap() - reappeared).length() < 0.001);
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn move_bar_hit_test_uses_the_same_smoothed_aim_as_the_pointer() {
        let mut interaction = Interaction::default();
        let mut panel = PanelPose::in_front(Vec3::ZERO, Quat::IDENTITY);
        let origin = Instant::now();
        interaction.update_at(
            &mut panel,
            [Controller::default(), pointing_at(Pos2::new(640., 400.))],
            None,
            origin,
        );
        let raw = Pos2::new(670., 400.);
        let mut hand = pointing_at(raw);
        let pointer = interaction.update_at(
            &mut panel,
            [Controller::default(), hand],
            None,
            origin + Duration::from_millis(11),
        );
        let handle =
            vsm_ui::egui::Rect::from_center_size(pointer.position.unwrap(), Vec2::splat(16.));
        assert!(!handle.contains(raw));
        hand.click = true;
        let pointer = interaction.update_at(
            &mut panel,
            [Controller::default(), hand],
            Some(handle),
            origin + Duration::from_millis(22),
        );
        assert!(
            interaction.moving(),
            "The displayed aim is over the handle even though the raw ray is beyond it"
        );
        assert!(pointer.position.is_none());
    }
    #[test]
    fn panel_is_world_fixed_and_aim_maps_to_pixels() {
        let head = Vec3::new(1., 1.7, 2.);
        let panel = PanelPose::in_front(head, Quat::IDENTITY);
        assert_eq!(panel.hit(head, Vec3::NEG_Z), Some(Pos2::new(640., 400.)));
        assert!(panel.hit(head, Vec3::Z).is_none());
        assert!(panel.hit(head + Vec3::X, Vec3::NEG_Z).is_none());
        let rotated = PanelPose::in_front(head, Quat::from_rotation_y(1.));
        let hit = rotated
            .hit(head, Quat::from_rotation_y(1.) * Vec3::NEG_Z)
            .unwrap();
        assert!((hit.x - 640.).abs() < 0.001);
    }
    #[test]
    fn tracking_loss_cancels_pressed_pointer_outside_the_ui() {
        let mut pointer = Pointer::default();
        pointer.update(Some(Pos2::new(10., 10.)), true, 0.);
        let events = pointer.update(None, false, 0.);
        assert!(
            matches!(events[1], Event::PointerButton { pos, pressed: false, .. } if pos.x < 0.)
        );
        assert!(matches!(events[2], Event::PointerGone));
        assert!(pointer.update(None, false, 0.).is_empty());
    }
    #[test]
    fn reentering_with_a_held_trigger_needs_a_release_before_clicking() {
        let mut pointer = Pointer::default();
        let pos = Some(Pos2::new(10., 10.));
        pointer.update(pos, true, 0.);
        pointer.update(None, true, 0.);
        assert!(
            !pointer
                .update(pos, true, 0.)
                .iter()
                .any(|e| matches!(e, Event::PointerButton { .. }))
        );
        pointer.update(pos, false, 0.);
        assert!(
            pointer
                .update(pos, true, 0.)
                .iter()
                .any(|e| matches!(e, Event::PointerButton { pressed: true, .. }))
        );
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn trigger_hysteresis_accepts_digital_and_analogue_and_resets_on_inactive() {
        let mut button = Button::default();
        assert!(!button.update(None, Some(0.5)));
        assert!(button.update(None, Some(0.56)));
        assert!(button.update(None, Some(0.45)));
        assert!(!button.update(None, Some(0.34)));
        assert!(button.update(Some(true), Some(0.)));
        assert!(!button.update(None, None));
        assert!(!button.update(None, Some(f32::NAN)));
        assert!(!button.update(Some(false), Some(0.5)));
    }
    #[cfg(target_os = "linux")]
    fn controller() -> Controller {
        let pose = PanelPose {
            position: Vec3::ZERO,
            orientation: Quat::IDENTITY,
        };
        Controller {
            aim: Some(pose),
            grip: Some(pose),
            ..Default::default()
        }
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn grabbing_preserves_offset_follows_rotation_and_releases_in_world_space() {
        let mut panel = PanelPose::in_front(Vec3::ZERO, Quat::IDENTITY);
        let mut interaction = Interaction::default();
        let mut hand = controller();
        interaction.update(&mut panel, [Controller::default(), hand], None);
        hand.grab = true;
        assert!(
            interaction
                .update(&mut panel, [Controller::default(), hand], None)
                .position
                .is_none()
        );
        assert!(interaction.moving());
        let rotated = PanelPose {
            position: Vec3::new(1., 0.5, 0.),
            orientation: Quat::from_rotation_y(0.5),
        };
        hand.grip = Some(rotated);
        interaction.update(&mut panel, [Controller::default(), hand], None);
        assert!(
            (panel.position - (rotated.position + rotated.orientation * Vec3::new(0., 0., -1.2)))
                .length()
                < 1e-5
        );
        assert!(panel.orientation.abs_diff_eq(rotated.orientation, 1e-5));
        let released = panel;
        hand.grab = false;
        interaction.update(&mut panel, [Controller::default(), hand], None);
        hand.grip = controller().grip;
        interaction.update(&mut panel, [Controller::default(), hand], None);
        assert!(!interaction.moving());
        assert_eq!(panel.position, released.position);
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn left_trigger_can_grab_the_bar_without_pressing_a_ui_control() {
        let mut panel = PanelPose::in_front(Vec3::ZERO, Quat::IDENTITY);
        let mut interaction = Interaction::default();
        let mut hand = controller();
        let handle = Some(vsm_ui::egui::Rect::from_center_size(
            Pos2::new(640., 400.),
            Vec2::splat(100.),
        ));
        interaction.update(&mut panel, [hand, Controller::default()], handle);
        hand.click = true;
        let state = interaction.update(&mut panel, [hand, Controller::default()], handle);
        assert!(interaction.moving());
        assert!(!state.pressed);
        assert!(state.position.is_none());
        // Losing tracking freezes the panel and does not resume a held grab.
        let frozen = panel;
        hand.grip = None;
        interaction.update(&mut panel, [hand, Controller::default()], handle);
        hand.grip = controller().grip;
        interaction.update(&mut panel, [hand, Controller::default()], handle);
        assert!(!interaction.moving());
        assert_eq!(panel.position, frozen.position);
        hand.click = false;
        interaction.update(&mut panel, [hand, Controller::default()], handle);
        hand.click = true;
        interaction.update(&mut panel, [hand, Controller::default()], handle);
        assert!(interaction.moving());
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn ordinary_trigger_reaches_ui_and_hiding_requires_neutral_input() {
        let mut panel = PanelPose::in_front(Vec3::ZERO, Quat::IDENTITY);
        let mut interaction = Interaction::default();
        let mut hand = controller();
        interaction.update(&mut panel, [hand, Controller::default()], None);
        hand.click = true;
        let state = interaction.update(&mut panel, [hand, Controller::default()], None);
        assert!(state.pressed);
        assert_eq!(state.position, Some(Pos2::new(640., 400.)));
        assert!(!interaction.moving());
        interaction.cancel();
        assert!(
            !interaction
                .update(&mut panel, [hand, Controller::default()], None)
                .pressed
        );
        hand.click = false;
        interaction.update(&mut panel, [hand, Controller::default()], None);
        hand.click = true;
        assert!(
            interaction
                .update(&mut panel, [hand, Controller::default()], None)
                .pressed
        );
    }
    #[test]
    fn summon_requires_two_distinct_presses_and_resets_on_loss() {
        let mut tap = DoubleTap::default();
        assert!(!tap.update(true, true, 1., 350));
        assert!(!tap.update(true, true, 1.1, 350));
        assert!(!tap.update(true, false, 1.15, 350));
        assert!(tap.update(true, true, 1.2, 350));
        tap.update(false, false, 1.3, 350);
        assert!(!tap.update(true, true, 1.4, 350));
    }
}

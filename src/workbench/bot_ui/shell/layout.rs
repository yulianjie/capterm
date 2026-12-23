use super::{PaneDrag, Side};
use crate::config::BotLayout;

#[derive(Clone, Copy)]
pub(super) struct PaneGeometry {
    pub left_mode: u8,
    pub docked: bool,
    pub rail: bool,
    pub nav_width: f32,
    pub panel_width: f32,
    pub can_pin: bool,
    pub nav_max: f32,
    pub panel_max: f32,
}

fn left_space(mode: u8, width: f32) -> f32 {
    match mode {
        2 => width + 1.,
        1 => 57.,
        _ => 0.,
    }
}
fn right_space(docked: bool, rail: bool, width: f32) -> f32 {
    if docked {
        width + 1.
    } else if rail {
        44.
    } else {
        0.
    }
}

pub(super) fn default_panel_width(tier: usize, preview: bool) -> f32 {
    match (preview, tier) {
        (true, 4) => 440.,
        (true, _) => 400.,
        (false, 4) => 360.,
        (false, _) => 320.,
    }
}

impl PaneGeometry {
    pub fn resolve(
        width: f32,
        tier: usize,
        prefs: &BotLayout,
        drag: Option<PaneDrag>,
        preview: bool,
    ) -> Self {
        let center_min = [0., 0., 480., 520., 560.][tier];
        let mut left_mode = prefs.left_mode[tier]
            .unwrap_or(tier.min(2) as u8)
            .min(tier.min(2) as u8);
        let mut docked =
            (preview && tier >= 3) || (tier >= 2 && prefs.right_open[tier].unwrap_or(tier >= 3));
        let mut rail = tier == 2 && !docked;
        let mut nav_width = drag
            .filter(|d| d.side == Side::Left)
            .map(|d| d.preferred)
            .or(prefs.left_width)
            .unwrap_or(if tier == 4 { 256. } else { 232. })
            .clamp(200., 360.);
        let panel_bound = (width * 0.45).floor().clamp(300., 600.);
        let mut panel_width = drag
            .filter(|d| d.side == Side::Right)
            .map(|d| d.preferred)
            .or(prefs.right_width)
            .unwrap_or(default_panel_width(tier, preview))
            .clamp(300., panel_bound);
        if docked {
            panel_width = panel_width
                .min((width - center_min - left_space(left_mode, nav_width) - 1.).max(300.));
        }
        if left_mode == 2 {
            nav_width = nav_width
                .min((width - center_min - right_space(docked, rail, panel_width) - 1.).max(200.));
        }
        let fits = |left, dock, rail| {
            width - left_space(left, nav_width) - right_space(dock, rail, panel_width) >= center_min
        };
        if !fits(left_mode, docked, rail) && docked {
            docked = false;
            rail = true;
        }
        if !fits(left_mode, docked, rail) && left_mode == 2 {
            left_mode = 1;
        }
        if !fits(left_mode, docked, rail) && rail {
            rail = false;
        }
        if !fits(left_mode, docked, rail) && left_mode == 1 {
            left_mode = 0;
        }
        let left = left_space(left_mode, nav_width);
        let can_pin = tier == 2 && width - left - 301. >= 480.;
        let nav_max =
            (width - center_min - right_space(docked, rail, panel_width) - 1.).clamp(200., 360.);
        let panel_max = (width - center_min - left - 1.).clamp(300., panel_bound);
        Self {
            left_mode,
            docked,
            rail,
            nav_width,
            panel_width,
            can_pin,
            nav_max,
            panel_max,
        }
    }
    pub fn left_space(self) -> f32 {
        left_space(self.left_mode, self.nav_width)
    }
    pub fn right_space(self) -> f32 {
        right_space(self.docked, self.rail, self.panel_width)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn artboard_panels_reserve_the_center_and_restore_saved_widths() {
        let mut prefs = BotLayout::default();
        let wide = PaneGeometry::resolve(1440., 4, &prefs, None, false);
        assert_eq!((wide.left_space(), wide.right_space()), (257., 361.));
        let compact = PaneGeometry::resolve(1024., 2, &prefs, None, false);
        assert!(compact.rail && compact.can_pin);
        assert!(!PaneGeometry::resolve(1013., 2, &prefs, None, false).can_pin);
        prefs.right_open[2] = Some(true);
        prefs.left_width = Some(360.);
        prefs.right_width = Some(580.);
        let tight = PaneGeometry::resolve(1024., 2, &prefs, None, false);
        assert!(1024. - tight.left_space() - tight.right_space() >= 480.);
        let restored = PaneGeometry::resolve(1650., 4, &prefs, None, false);
        assert_eq!((restored.nav_width, restored.panel_width), (360., 580.));
    }

    #[test]
    fn preview_temporarily_opens_wide_panes_and_uses_a_drawer_when_compact() {
        let mut prefs = BotLayout::default();
        prefs.right_open[4] = Some(false);
        let wide = PaneGeometry::resolve(1440., 4, &prefs, None, true);
        assert!(wide.docked);
        assert_eq!(wide.panel_width, 440.);
        assert!(!PaneGeometry::resolve(1440., 4, &prefs, None, false).docked);
        assert!(!PaneGeometry::resolve(1024., 2, &prefs, None, true).docked);
        assert!(!PaneGeometry::resolve(560., 0, &prefs, None, true).docked);
    }
}

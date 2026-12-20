use ratatui::style::Color;

use crate::tmux::{self, AgentType, PaneAttention, PaneStatus};

/// Runtime color theme, loaded from tmux @sidebar_color_* variables on startup.
/// Overrides may be xterm-256 indexes or six-digit RGB hex values.
/// Falls back to defaults if tmux variables are not set.
#[derive(Debug, Clone)]
pub struct ColorTheme {
    /// Accent color shared by every "active / focused" affordance:
    /// the `┃` marker on the active pane, the focused repo header, the
    /// bottom panel border when Activity/Git is focused, and the repo
    /// popup border.
    pub accent: Color,
    /// Left-gutter marker color for flagged ("inbox pin") rows — the
    /// orange `┃` on a row the user wants to come back to. When a row
    /// is both flagged and active, the flag wins the gutter.
    pub flag: Color,
    pub border_inactive: Color,
    pub status_running: Color,
    pub status_waiting: Color,
    pub status_idle: Color,
    pub status_error: Color,
    pub status_unknown: Color,
    pub filter_inactive: Color,
    pub agent_claude: Color,
    pub agent_codex: Color,
    pub agent_opencode: Color,
    pub agent_hermes: Color,
    pub agent_antigravity: Color,
    pub text_active: Color,
    pub text_muted: Color,
    pub text_inactive: Color,
    /// Window-level header (`@sidebar_session_windows` /
    /// `@sidebar_worktree_windows`): the `index:name` line under a
    /// group title. `Indexed(249)` keeps a
    /// clear step below the group title's `text_active` (255) — the
    /// gray ramp between 255 and the detail rows' 244 has no room for a
    /// third distinct level, so the header shares its lightness with the
    /// detail text and lets indent and the `index:` prefix carry the
    /// structure. While a pane of the window holds the terminal the
    /// header takes [`ColorTheme::window_header_focus_color`] instead —
    /// a lightened tint of the accent — so the lit breadcrumb still
    /// reads parent → child.
    pub window_header: Color,
    pub session_header: Color,
    pub port: Color,
    pub wait_reason: Color,
    pub selection_bg: Color,
    /// Opt-in sidebar background painted under every cell of the frame —
    /// the agent list, popups, and help overlay. `None` (the default)
    /// leaves cells on the terminal's own background, so transparent
    /// terminals stay transparent; `Some` is stamped onto the buffer at
    /// the start of each frame and re-applied after every `Clear`
    /// widget, which resets cells back to the default background.
    pub background: Option<Color>,
    pub branch: Color,
    pub badge_danger: Color,
    pub badge_auto: Color,
    pub badge_plan: Color,
    pub task_progress: Color,
    /// Base color for non-agent (process) window rows — the triangle
    /// glyph on busy rows and the peak of the PROCESS_PULSE breathe on
    /// task rows. Hot pink: the only hue family the palette doesn't
    /// already claim, so a stack of open processes reads apart from the
    /// agent greens and never trips the error/warning temperature.
    pub process: Color,
    pub subagent: Color,
    pub commit_hash: Color,
    pub diff_added: Color,
    pub diff_deleted: Color,
    pub file_change: Color,
    pub pr_link: Color,
    pub section_title: Color,
    pub activity_timestamp: Color,
}

impl Default for ColorTheme {
    fn default() -> Self {
        Self {
            accent: Color::Indexed(153),
            // Orange — reads as a "sticky note" next to the blue active
            // accent without colliding with any status color.
            flag: Color::Indexed(208),
            border_inactive: Color::Indexed(240),
            status_running: Color::Indexed(114),
            status_waiting: Color::Indexed(221),
            status_idle: Color::Indexed(110),
            status_error: Color::Indexed(167),
            status_unknown: Color::Indexed(244),
            filter_inactive: Color::Indexed(245),
            // Claude's brand color is #D97757; xterm 173 (#d7875f) is the
            // nearest 256-cube point (174 reads salmon-pink, not orange).
            agent_claude: Color::Indexed(173),
            agent_codex: Color::Indexed(141),
            // Muted sky blue (#5fafd7) — same hue as the OpenCode brand
            // blue, pulled down from the neon #87d7ff (117) so the agent
            // name reads matte instead of glowing.
            agent_opencode: Color::Indexed(74),
            agent_hermes: Color::Indexed(214),
            // Muted jade (#5faf87) — a desaturated aquamarine, the matte
            // counterpart of 78. The agent palette already holds a
            // terracotta (claude), periwinkle (codex), muted sky blue
            // (opencode), and gold (hermes); a second blue would read as
            // OpenCode's.
            agent_antigravity: Color::Indexed(72),

            text_active: Color::Indexed(255),
            text_muted: Color::Indexed(252),
            text_inactive: Color::Indexed(244),
            window_header: Color::Indexed(249),
            session_header: Color::Indexed(39),
            port: Color::Indexed(246),
            wait_reason: Color::Indexed(221),
            selection_bg: Color::Indexed(237),
            background: None,
            branch: Color::Indexed(109),
            badge_danger: Color::Indexed(167),
            badge_auto: Color::Indexed(221),
            badge_plan: Color::Indexed(117),
            task_progress: Color::Indexed(223),
            // Hot pink — the triangle family for processes. The one hue
            // family the palette leaves unclaimed: nothing else renders
            // pink, and unlike orange it carries no warning subtext
            // (error 167, waiting 221, flag 208 all live nearby).
            process: Color::Indexed(207),
            subagent: Color::Indexed(73),
            commit_hash: Color::Indexed(221),
            diff_added: Color::Indexed(114),
            diff_deleted: Color::Indexed(174),
            file_change: Color::Indexed(221),
            pr_link: Color::Indexed(117),
            section_title: Color::Indexed(109),
            activity_timestamp: Color::Indexed(109),
        }
    }
}

impl ColorTheme {
    /// Load colors from tmux @sidebar_color_* variables, falling back to defaults.
    /// Fetches all global options in a single tmux call to avoid N subprocess forks.
    pub fn from_tmux() -> Self {
        let all_opts = tmux::get_all_global_options();
        Self::from_options(&all_opts)
    }

    fn from_options(all_opts: &std::collections::HashMap<String, String>) -> Self {
        let mut theme = Self::default();

        let read = |var: &str, fallback: Color| -> Color {
            all_opts
                .get(var)
                .and_then(|s| parse_tmux_color(s))
                .unwrap_or(fallback)
        };

        theme.accent = read(tmux::SIDEBAR_COLOR_ACCENT, theme.accent);
        theme.flag = read(tmux::SIDEBAR_COLOR_FLAG, theme.flag);
        theme.border_inactive = read(tmux::SIDEBAR_COLOR_BORDER, theme.border_inactive);
        theme.status_running = read(tmux::SIDEBAR_COLOR_RUNNING, theme.status_running);
        theme.status_waiting = read(tmux::SIDEBAR_COLOR_WAITING, theme.status_waiting);
        theme.status_idle = read(tmux::SIDEBAR_COLOR_IDLE, theme.status_idle);
        theme.status_error = read(tmux::SIDEBAR_COLOR_ERROR, theme.status_error);
        theme.filter_inactive = read(tmux::SIDEBAR_COLOR_FILTER_INACTIVE, theme.filter_inactive);
        theme.agent_claude = read(tmux::SIDEBAR_COLOR_AGENT_CLAUDE, theme.agent_claude);
        theme.agent_codex = read(tmux::SIDEBAR_COLOR_AGENT_CODEX, theme.agent_codex);
        theme.agent_opencode = read(tmux::SIDEBAR_COLOR_AGENT_OPENCODE, theme.agent_opencode);
        theme.agent_hermes = read(tmux::SIDEBAR_COLOR_AGENT_HERMES, theme.agent_hermes);
        theme.agent_antigravity = read(
            tmux::SIDEBAR_COLOR_AGENT_ANTIGRAVITY,
            theme.agent_antigravity,
        );
        theme.text_active = read(tmux::SIDEBAR_COLOR_TEXT_ACTIVE, theme.text_active);
        theme.text_muted = read(tmux::SIDEBAR_COLOR_TEXT_MUTED, theme.text_muted);
        theme.text_inactive = read(tmux::SIDEBAR_COLOR_TEXT_INACTIVE, theme.text_inactive);
        theme.window_header = read(tmux::SIDEBAR_COLOR_WINDOW_HEADER, theme.window_header);
        theme.session_header = read(tmux::SIDEBAR_COLOR_SESSION, theme.session_header);
        theme.port = read(tmux::SIDEBAR_COLOR_PORT, theme.port);
        theme.wait_reason = read(tmux::SIDEBAR_COLOR_WAIT_REASON, theme.wait_reason);
        theme.selection_bg = read(tmux::SIDEBAR_COLOR_SELECTION, theme.selection_bg);
        theme.branch = read(tmux::SIDEBAR_COLOR_BRANCH, theme.branch);
        theme.task_progress = read(tmux::SIDEBAR_COLOR_TASK_PROGRESS, theme.task_progress);
        theme.process = read(tmux::SIDEBAR_COLOR_PROCESS, theme.process);
        theme.subagent = read(tmux::SIDEBAR_COLOR_SUBAGENT, theme.subagent);
        theme.commit_hash = read(tmux::SIDEBAR_COLOR_COMMIT_HASH, theme.commit_hash);
        theme.diff_added = read(tmux::SIDEBAR_COLOR_DIFF_ADDED, theme.diff_added);
        theme.diff_deleted = read(tmux::SIDEBAR_COLOR_DIFF_DELETED, theme.diff_deleted);
        theme.file_change = read(tmux::SIDEBAR_COLOR_FILE_CHANGE, theme.file_change);
        theme.pr_link = read(tmux::SIDEBAR_COLOR_PR_LINK, theme.pr_link);
        theme.section_title = read(tmux::SIDEBAR_COLOR_SECTION_TITLE, theme.section_title);
        theme.activity_timestamp = read(
            tmux::SIDEBAR_COLOR_ACTIVITY_TIMESTAMP,
            theme.activity_timestamp,
        );
        // Unlike the palette fields above, an unset (or unparseable)
        // background means "no background": cells keep the terminal's
        // own, which is what preserves transparency by default.
        theme.background = all_opts
            .get(tmux::SIDEBAR_COLOR_BACKGROUND)
            .and_then(|s| parse_tmux_color(s));

        theme
    }

    /// Focus color for the session-mode window header: the accent
    /// lightened to a 50% white tint. A brighter, softer shade of the
    /// session title's highlight hue — clearly above the resting gray
    /// and clearly off the title's full saturation, so the selected
    /// group reads as a two-step breadcrumb instead of twins.
    pub fn window_header_focus_color(&self) -> Color {
        tint_color(self.accent, 0.5)
    }

    pub fn status_color(&self, status: &PaneStatus) -> Color {
        match status {
            PaneStatus::Running => self.status_running,
            PaneStatus::Background => self.status_running,
            PaneStatus::Waiting => self.status_waiting,
            PaneStatus::Idle => self.status_idle,
            PaneStatus::Error => self.status_error,
            PaneStatus::Unknown => self.status_unknown,
        }
    }

    /// Icon color for an attention flag, or `None` when the pane has
    /// no flag and should fall back to `status_color`. `Done` breathes
    /// green on the 200ms spinner tick so an unseen finished turn reads
    /// as "flashing, come look" until the pane is focused.
    pub fn attention_color(&self, attention: PaneAttention, spinner_frame: usize) -> Option<Color> {
        match attention {
            PaneAttention::None => None,
            PaneAttention::Notification => Some(self.status_waiting),
            PaneAttention::Done => {
                let idx = crate::DONE_PULSE[spinner_frame % crate::DONE_PULSE.len()];
                Some(Color::Indexed(idx))
            }
        }
    }

    /// Magenta breathe for working process triangles — the process
    /// counterpart to the agents' green [`SPINNER_PULSE`], so a pulsing
    /// triangle reads "process doing work" in a hue nothing else uses.
    /// The cycle repeats once past the end of the table.
    pub fn process_pulse_color(&self, spinner_frame: usize) -> Color {
        let idx = crate::PROCESS_PULSE[spinner_frame % crate::PROCESS_PULSE.len()];
        Color::Indexed(idx)
    }

    /// Shared ramp lookup for the chyron phase colors — the ramps are
    /// static constants in [`crate`] (see `CHYRON_DONE`), so the phases
    /// read the same table the flash/linger/fade docs describe.
    fn chyron_ramp(kind: crate::state::ChyronKind) -> &'static [u8] {
        match kind {
            crate::state::ChyronKind::Done => crate::CHYRON_DONE,
            crate::state::ChyronKind::Waiting => crate::CHYRON_WAITING,
            crate::state::ChyronKind::Failed => crate::CHYRON_FAILED,
            crate::state::ChyronKind::Info => crate::CHYRON_INFO,
        }
    }

    /// Chyron foreground for a fade frame: the event's hue walking from
    /// its linger step down toward the muted rest color. `frame` is the
    /// zero-based fade frame (see `state::chyron::ChyronPhase`).
    /// Mirrors [`Self::attention_color`]'s ramp indexing; the ramps are
    /// static constants like `DONE_PULSE`, so the flash reads the same
    /// on every terminal regardless of theme overrides. Ramp step 0 is
    /// the flash foreground and step 1 the linger foreground, so the
    /// fade starts at step 2.
    pub fn chyron_color(&self, kind: crate::state::ChyronKind, frame: usize) -> Color {
        let ramp = Self::chyron_ramp(kind);
        let idx = (2 + frame).min(ramp.len() - 1);
        Color::Indexed(ramp[idx])
    }

    /// Chyron foreground for the linger phase: the event hue one step
    /// below the flash — the same family the row status icons read in,
    /// plain text on the default background.
    pub fn chyron_linger_fg(&self, kind: crate::state::ChyronKind) -> Color {
        Color::Indexed(Self::chyron_ramp(kind)[1])
    }

    /// The event hue at full strength (flash-frame foreground): ramp
    /// step 0 directly — routing through [`Self::chyron_color`] used to
    /// land on the first fade step instead (audit B-04).
    pub fn chyron_flash_fg(&self, kind: crate::state::ChyronKind) -> Color {
        Color::Indexed(Self::chyron_ramp(kind)[0])
    }

    pub fn agent_color(&self, agent: &AgentType) -> Color {
        match agent {
            AgentType::Claude => self.agent_claude,
            AgentType::Codex => self.agent_codex,
            AgentType::OpenCode => self.agent_opencode,
            AgentType::Hermes => self.agent_hermes,
            AgentType::Antigravity => self.agent_antigravity,
            AgentType::Unknown => self.status_unknown,
        }
    }
}

/// The xterm 256-color cube's green-level values; channel `i` of cube
/// color `n` is `CUBE_LEVELS[i]`.
const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];

/// Blend a color toward white by `factor` (0.0-1.0) — a lighter tint
/// of the same hue. Indexed cube and grayscale entries (16-255)
/// quantize back to the nearest 6×6×6 cube index so the result stays a
/// 256-color index (the palette's idiom, and what the styled test
/// snapshots annotate). RGB colors scale per channel and stay RGB.
/// System colors 0-15 are terminal-defined, so they pass through
/// unchanged rather than guessing at a palette.
pub fn tint_color(color: Color, factor: f32) -> Color {
    let tint = |c: u8| (f32::from(c) * (1.0 - factor) + 255.0 * factor).round() as u8;
    let (r, g, b) = match color {
        Color::Rgb(r, g, b) => return Color::Rgb(tint(r), tint(g), tint(b)),
        Color::Indexed(n) if n >= 16 => indexed_to_rgb(n),
        _ => return color,
    };
    Color::Indexed(nearest_256(tint(r), tint(g), tint(b)))
}

/// Blend a color toward black by `factor` (0.0-1.0) — the dark
/// counterpart to [`tint_color`], used where a background band must sit
/// quieter than the palette color it derives from (the TODO panel's
/// full-width row washes). Same quantization and pass-through rules as
/// [`tint_color`], except the indexed quantizer scans the grayscale ramp
/// too: dark blends land near #2b2b2b, where the 6×6×6 cube has nothing
/// between black and #5f5f5f but the ramp steps every 10 units.
pub fn shade_color(color: Color, factor: f32) -> Color {
    let shade = |c: u8| (f32::from(c) * (1.0 - factor)).round() as u8;
    let (r, g, b) = match color {
        Color::Rgb(r, g, b) => return Color::Rgb(shade(r), shade(g), shade(b)),
        Color::Indexed(n) if n >= 16 => indexed_to_rgb(n),
        _ => return color,
    };
    Color::Indexed(nearest_256(shade(r), shade(g), shade(b)))
}

/// Nearest 256-color index for an RGB triple, scanning the 6×6×6 cube
/// and the 232-255 grayscale ramp.
fn nearest_256(r: u8, g: u8, b: u8) -> u8 {
    let mut best = 16u8;
    let mut best_dist = u32::MAX;
    for i in 16..=255u8 {
        let (cr, cg, cb) = indexed_to_rgb(i);
        let dr = i32::from(cr) - i32::from(r);
        let dg = i32::from(cg) - i32::from(g);
        let db = i32::from(cb) - i32::from(b);
        let dist = (dr * dr + dg * dg + db * db) as u32;
        if dist < best_dist {
            best_dist = dist;
            best = i;
        }
    }
    best
}

fn indexed_to_rgb(n: u8) -> (u8, u8, u8) {
    if n >= 232 {
        let gray = 8 + (n - 232) * 10;
        (gray, gray, gray)
    } else {
        let d = n - 16;
        (
            CUBE_LEVELS[(d / 36) as usize],
            CUBE_LEVELS[((d % 36) / 6) as usize],
            CUBE_LEVELS[(d % 6) as usize],
        )
    }
}

fn parse_tmux_color(value: &str) -> Option<Color> {
    let value = value.trim();
    if let Ok(index) = value.parse::<u8>() {
        return Some(Color::Indexed(index));
    }

    let hex = value.strip_prefix('#').unwrap_or(value);
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }

    let rgb = u32::from_str_radix(hex, 16).ok()?;
    Some(Color::Rgb(
        ((rgb >> 16) & 0xff) as u8,
        ((rgb >> 8) & 0xff) as u8,
        (rgb & 0xff) as u8,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    #[test]
    fn attention_color_none_is_transparent() {
        let theme = ColorTheme::default();
        assert_eq!(theme.attention_color(PaneAttention::None, 0), None);
    }

    #[test]
    fn attention_color_notification_is_waiting() {
        let theme = ColorTheme::default();
        assert_eq!(
            theme.attention_color(PaneAttention::Notification, 3),
            Some(theme.status_waiting)
        );
    }

    #[test]
    fn attention_color_done_cycles_green_pulse() {
        let theme = ColorTheme::default();
        let first = theme.attention_color(PaneAttention::Done, 0).unwrap();
        let peak = theme.attention_color(PaneAttention::Done, 3).unwrap();
        assert_eq!(first, Color::Indexed(22), "pulse starts dark");
        assert_eq!(peak, Color::Indexed(114), "pulse peaks at running green");
        // The cycle repeats once past the end of the table.
        assert_eq!(
            theme.attention_color(PaneAttention::Done, 6).unwrap(),
            first
        );
    }

    #[test]
    fn process_pulse_color_breathes_magenta() {
        let theme = ColorTheme::default();
        assert_eq!(theme.process, Color::Indexed(207), "base is hot pink");
        let first = theme.process_pulse_color(0);
        let floor = theme.process_pulse_color(1);
        let peak = theme.process_pulse_color(4);
        assert_eq!(first, Color::Indexed(213), "pulse starts as light orchid");
        assert_eq!(
            floor,
            Color::Indexed(207),
            "floor is hot pink, not dark orchid"
        );
        assert_eq!(peak, Color::Indexed(219), "pulse peaks at pale pink");
        // The cycle repeats once past the end of the table.
        assert_eq!(theme.process_pulse_color(8), first);
    }

    #[test]
    fn chyron_phases_read_exact_ramp_indices_per_kind() {
        // Audit B-04: chyron_color indexed the raw frame number into
        // Color::Indexed — ANSI greens and a rainbow fade — instead of
        // the event's ramp, and the flash routed through the fade's
        // `2 + frame` step and landed on ramp[2]. Lock every phase to
        // its exact 256-color entry per ChyronKind.
        let theme = ColorTheme::default();
        let cases = [
            (crate::state::ChyronKind::Done, crate::CHYRON_DONE),
            (crate::state::ChyronKind::Waiting, crate::CHYRON_WAITING),
            (crate::state::ChyronKind::Failed, crate::CHYRON_FAILED),
            (crate::state::ChyronKind::Info, crate::CHYRON_INFO),
        ];
        for (kind, ramp) in cases {
            // Flash and linger: ramp steps 0 and 1, never the fade.
            assert_eq!(theme.chyron_flash_fg(kind), Color::Indexed(ramp[0]));
            assert_eq!(theme.chyron_linger_fg(kind), Color::Indexed(ramp[1]));
            // The fade walks the remaining steps and clamps to the last
            // one (the muted rest color) instead of cycling into ANSI
            // colors.
            for frame in 0..ramp.len() {
                let expected = ramp.get(2 + frame).copied().unwrap_or(ramp[ramp.len() - 1]);
                assert_eq!(
                    theme.chyron_color(kind, frame),
                    Color::Indexed(expected),
                    "{kind:?} fade frame {frame}"
                );
            }
            // Deep past the ramp: still the last step.
            assert_eq!(
                theme.chyron_color(kind, 100),
                Color::Indexed(ramp[ramp.len() - 1])
            );
        }
        // The fade's first step is one step below the linger color.
        assert_ne!(
            theme.chyron_color(crate::state::ChyronKind::Done, 0),
            theme.chyron_linger_fg(crate::state::ChyronKind::Done)
        );
    }

    #[test]
    fn spinner_frame_period_is_a_multiple_of_every_pulse_cycle() {
        // Audit B-49: the frame counter wrapped at SPINNER_PULSE.len()
        // (8), making the 6-step done pulse double-blink every 1.6s.
        // It now wraps at the least common multiple of the pulse
        // tables, so every consumer's `% len` cycle is seamless.
        assert_eq!(crate::SPINNER_FRAME_PERIOD, 24);
        for table in [
            crate::SPINNER_PULSE,
            crate::DONE_PULSE,
            crate::PROCESS_PULSE,
        ] {
            assert_eq!(
                crate::SPINNER_FRAME_PERIOD % table.len(),
                0,
                "the counter's wrap must not interrupt this pulse"
            );
        }
    }

    #[test]
    fn tint_color_lightens_indexed_through_the_cube() {
        // The pale-sky-blue accent (153) at the window-header focus
        // tint: (175,215,255) blended halfway to white, quantized back
        // to the cube.
        assert_eq!(tint_color(Color::Indexed(153), 0.5), Color::Indexed(189));
        // Near-white input rounds up into the brightest cube corner.
        assert_eq!(tint_color(Color::Indexed(255), 0.5), Color::Indexed(231));
    }

    #[test]
    fn tint_color_blends_rgb_per_channel() {
        // A soft-blue custom accent at the focus tint.
        assert_eq!(
            tint_color(Color::Rgb(126, 156, 216), 0.5),
            Color::Rgb(191, 206, 236)
        );
    }

    #[test]
    fn tint_color_passes_system_colors_through() {
        // 0-15 are terminal-defined; tinting would guess at a palette.
        assert_eq!(tint_color(Color::Indexed(4), 0.5), Color::Indexed(4));
    }

    #[test]
    fn shade_color_is_tint_colors_dark_counterpart() {
        // 50% toward black: 239 (#4e4e4e) lands mid-ramp, where the
        // grayscale entries beat the cube (which has nothing between
        // black and #5f5f5f).
        assert_eq!(shade_color(Color::Indexed(239), 0.5), Color::Indexed(235));
        // 35% — the TODO row wash — sits three ramp steps below the
        // selection gray.
        assert_eq!(shade_color(Color::Indexed(239), 0.35), Color::Indexed(236));
        // Full black collapses onto cube black; passthrough at 0.
        assert_eq!(shade_color(Color::Indexed(239), 1.0), Color::Indexed(16));
        assert_eq!(shade_color(Color::Indexed(239), 0.0), Color::Indexed(239));
    }

    #[test]
    fn shade_color_scales_rgb_per_channel() {
        assert_eq!(
            shade_color(Color::Rgb(126, 156, 216), 0.5),
            Color::Rgb(63, 78, 108)
        );
    }

    #[test]
    fn shade_color_passes_system_colors_through() {
        assert_eq!(shade_color(Color::Indexed(4), 0.5), Color::Indexed(4));
    }

    #[test]
    fn status_color_normal() {
        let theme = ColorTheme::default();
        assert_eq!(
            theme.status_color(&PaneStatus::Running),
            Color::Indexed(114)
        );
        assert_eq!(
            theme.status_color(&PaneStatus::Waiting),
            Color::Indexed(221)
        );
        assert_eq!(theme.status_color(&PaneStatus::Idle), Color::Indexed(110));
        assert_eq!(theme.status_color(&PaneStatus::Error), Color::Indexed(167));
        assert_eq!(
            theme.status_color(&PaneStatus::Unknown),
            Color::Indexed(244)
        );
    }

    #[test]
    fn agent_color_all() {
        let theme = ColorTheme::default();
        assert_eq!(theme.agent_color(&AgentType::Claude), Color::Indexed(173));
        assert_eq!(theme.agent_color(&AgentType::Codex), Color::Indexed(141));
        assert_eq!(theme.agent_color(&AgentType::OpenCode), Color::Indexed(74));
        assert_eq!(theme.agent_color(&AgentType::Hermes), Color::Indexed(214));
        assert_eq!(
            theme.agent_color(&AgentType::Antigravity),
            Color::Indexed(72)
        );
        assert_eq!(theme.agent_color(&AgentType::Unknown), theme.status_unknown);
    }

    #[test]
    fn from_options_accepts_hex_and_indexed_colors() {
        let mut options = std::collections::HashMap::new();
        options.insert(
            tmux::SIDEBAR_COLOR_ACCENT.to_string(),
            "#1a2b3c".to_string(),
        );
        options.insert(
            tmux::SIDEBAR_COLOR_AGENT_CODEX.to_string(),
            "d0e7ff".to_string(),
        );
        options.insert(tmux::SIDEBAR_COLOR_BORDER.to_string(), "42".to_string());

        let theme = ColorTheme::from_options(&options);

        assert_eq!(theme.accent, Color::Rgb(0x1a, 0x2b, 0x3c));
        assert_eq!(theme.agent_codex, Color::Rgb(0xd0, 0xe7, 0xff));
        assert_eq!(theme.border_inactive, Color::Indexed(42));
    }

    #[test]
    fn from_options_falls_back_for_invalid_colors() {
        let mut options = std::collections::HashMap::new();
        options.insert(tmux::SIDEBAR_COLOR_ACCENT.to_string(), "#12".to_string());
        options.insert(
            tmux::SIDEBAR_COLOR_AGENT_CLAUDE.to_string(),
            "not-a-color".to_string(),
        );
        options.insert(tmux::SIDEBAR_COLOR_BORDER.to_string(), "256".to_string());

        let theme = ColorTheme::from_options(&options);
        let default_theme = ColorTheme::default();

        assert_eq!(theme.accent, default_theme.accent);
        assert_eq!(theme.agent_claude, default_theme.agent_claude);
        assert_eq!(theme.border_inactive, default_theme.border_inactive);
    }

    #[test]
    fn background_defaults_to_none() {
        assert_eq!(ColorTheme::default().background, None);
    }

    #[test]
    fn from_options_accepts_hex_and_indexed_background() {
        let mut options = std::collections::HashMap::new();
        options.insert(
            tmux::SIDEBAR_COLOR_BACKGROUND.to_string(),
            "#1e1e2e".to_string(),
        );
        assert_eq!(
            ColorTheme::from_options(&options).background,
            Some(Color::Rgb(0x1e, 0x1e, 0x2e))
        );

        options.insert(
            tmux::SIDEBAR_COLOR_BACKGROUND.to_string(),
            "236".to_string(),
        );
        assert_eq!(
            ColorTheme::from_options(&options).background,
            Some(Color::Indexed(236))
        );
    }

    #[test]
    fn from_options_leaves_background_none_for_unset_and_invalid() {
        // Unset: no option at all.
        assert_eq!(
            ColorTheme::from_options(&std::collections::HashMap::new()).background,
            None
        );
        // Invalid values fall back to "no background" too — the default
        // state is nothing painted, never a guessed color.
        let mut options = std::collections::HashMap::new();
        options.insert(
            tmux::SIDEBAR_COLOR_BACKGROUND.to_string(),
            "not-a-color".to_string(),
        );
        assert_eq!(ColorTheme::from_options(&options).background, None);
        options.insert(tmux::SIDEBAR_COLOR_BACKGROUND.to_string(), String::new());
        assert_eq!(ColorTheme::from_options(&options).background, None);
    }
}

use ratatui::{Frame, layout::Rect, style::Color};

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    clap::ValueEnum,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    #[default]
    Linear,
    LinearLight,
    Dark,
    Light,
    Dracula,
    Gruvbox,
    TokyoNight,
    CatppuccinMocha,
    CatppuccinLatte,
    RosePine,
    Nord,
}

pub const BASE: [Color; 12] = [
    Color::Rgb(13, 17, 26),
    Color::Rgb(20, 27, 40),
    Color::Rgb(51, 65, 85),
    Color::Rgb(220, 229, 244),
    Color::Rgb(140, 157, 181),
    Color::Rgb(89, 217, 220),
    Color::Rgb(255, 190, 100),
    Color::Rgb(34, 59, 76),
    Color::Rgb(28, 48, 59),
    Color::Rgb(126, 223, 167),
    Color::Rgb(44, 40, 32),
    Color::Rgb(192, 154, 255),
];

impl Theme {
    pub const ALL: [Self; 11] = [
        Self::Linear,
        Self::LinearLight,
        Self::Dark,
        Self::Light,
        Self::Dracula,
        Self::Gruvbox,
        Self::TokyoNight,
        Self::CatppuccinMocha,
        Self::CatppuccinLatte,
        Self::RosePine,
        Self::Nord,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Linear => "Linear",
            Self::LinearLight => "Linear Light",
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::Dracula => "Dracula",
            Self::Gruvbox => "Gruvbox",
            Self::TokyoNight => "Tokyo Night",
            Self::CatppuccinMocha => "Catppuccin Mocha",
            Self::CatppuccinLatte => "Catppuccin Latte",
            Self::RosePine => "Rose Pine",
            Self::Nord => "Nord",
        }
    }

    fn palette(self) -> [Color; 12] {
        let colors = match self {
            Self::Linear => [
                (8, 9, 10),
                (15, 16, 17),
                (35, 37, 42),
                (247, 248, 248),
                (138, 143, 152),
                (113, 112, 255),
                (228, 182, 108),
                (35, 35, 38),
                (24, 24, 47),
                (120, 201, 150),
                (48, 39, 25),
                (130, 143, 255),
            ],
            Self::LinearLight => [
                (255, 255, 255),
                (251, 251, 251),
                (230, 230, 230),
                (40, 42, 48),
                (96, 100, 108),
                (89, 101, 191),
                (138, 86, 9),
                (235, 235, 235),
                (240, 241, 250),
                (38, 118, 68),
                (255, 245, 227),
                (89, 101, 191),
            ],
            Self::Dark => return BASE,
            Self::Light => [
                (240, 244, 248),
                (255, 255, 255),
                (140, 155, 172),
                (25, 38, 55),
                (80, 95, 115),
                (0, 95, 115),
                (145, 66, 0),
                (208, 232, 245),
                (222, 239, 247),
                (25, 110, 56),
                (255, 240, 214),
                (112, 58, 158),
            ],
            Self::Dracula => [
                (32, 34, 44),
                (40, 42, 54),
                (98, 114, 164),
                (248, 248, 242),
                (170, 179, 207),
                (139, 233, 253),
                (255, 184, 108),
                (68, 71, 90),
                (55, 60, 80),
                (80, 250, 123),
                (67, 55, 49),
                (189, 147, 249),
            ],
            Self::Gruvbox => [
                (29, 32, 33),
                (40, 40, 40),
                (102, 92, 84),
                (235, 219, 178),
                (189, 174, 147),
                (142, 192, 124),
                (250, 189, 47),
                (80, 73, 69),
                (60, 56, 54),
                (184, 187, 38),
                (66, 57, 34),
                (211, 134, 155),
            ],
            Self::TokyoNight => [
                (26, 27, 38),
                (31, 35, 53),
                (65, 72, 104),
                (192, 202, 245),
                (169, 177, 214),
                (125, 207, 255),
                (255, 158, 100),
                (40, 52, 87),
                (41, 46, 66),
                (158, 206, 106),
                (61, 44, 45),
                (187, 154, 247),
            ],
            Self::CatppuccinMocha => [
                (24, 24, 37),
                (30, 30, 46),
                (88, 91, 112),
                (205, 214, 244),
                (166, 173, 200),
                (137, 220, 235),
                (250, 179, 135),
                (69, 71, 90),
                (49, 50, 68),
                (166, 227, 161),
                (69, 58, 64),
                (203, 166, 247),
            ],
            Self::CatppuccinLatte => [
                (220, 224, 232),
                (239, 241, 245),
                (140, 143, 161),
                (76, 79, 105),
                (108, 111, 133),
                (0, 115, 124),
                (155, 72, 0),
                (188, 208, 228),
                (204, 208, 218),
                (39, 113, 28),
                (242, 225, 209),
                (114, 55, 169),
            ],
            Self::RosePine => [
                (25, 23, 36),
                (31, 29, 46),
                (82, 79, 103),
                (224, 222, 244),
                (179, 176, 201),
                (156, 207, 216),
                (246, 193, 119),
                (64, 61, 82),
                (42, 39, 63),
                (167, 208, 185),
                (65, 47, 53),
                (196, 167, 231),
            ],
            Self::Nord => [
                (36, 41, 51),
                (46, 52, 64),
                (76, 86, 106),
                (236, 239, 244),
                (184, 195, 212),
                (136, 192, 208),
                (235, 203, 139),
                (67, 76, 94),
                (59, 66, 82),
                (163, 190, 140),
                (65, 58, 50),
                (180, 142, 173),
            ],
        };
        colors.map(|(r, g, b)| Color::Rgb(r, g, b))
    }

    // Widgets use semantic base swatches. Translate only UI cells, never PTY output.
    pub fn apply(self, frame: &mut Frame, area: Rect, terminal_screen: Option<Rect>) {
        if self == Self::Dark {
            return;
        }
        let palette = self.palette();
        let translate = |color| {
            BASE.iter()
                .position(|base| *base == color)
                .map_or(color, |index| palette[index])
        };
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                if terminal_screen.is_some_and(|screen| screen.contains((x, y).into())) {
                    continue;
                }
                let cell = &mut frame.buffer_mut()[(x, y)];
                cell.fg = translate(cell.fg);
                cell.bg = translate(cell.bg);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend, style::Style, widgets::Block};

    #[test]
    fn palettes_change_ui_but_preserve_terminal_rgb_and_other_pane() {
        for theme in Theme::ALL.into_iter().filter(|theme| *theme != Theme::Dark) {
            let mut terminal = Terminal::new(TestBackend::new(8, 3)).unwrap();
            terminal
                .draw(|frame| {
                    frame.render_widget(
                        Block::default().style(Style::default().fg(BASE[5]).bg(BASE[1])),
                        frame.area(),
                    );
                    theme.apply(frame, Rect::new(0, 0, 4, 3), Some(Rect::new(1, 1, 2, 1)));
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            assert_ne!(buffer[(0, 0)].bg, BASE[1]);
            assert_eq!(buffer[(0, 0)].fg, theme.palette()[5]);
            assert_eq!(buffer[(1, 1)].fg, BASE[5]);
            assert_eq!(buffer[(4, 0)].bg, BASE[1]);
        }
    }

    #[test]
    fn linear_themes_translate_ui_surfaces_and_preserve_terminal_ansi() {
        for theme in [Theme::Linear, Theme::LinearLight] {
            let mut terminal = Terminal::new(TestBackend::new(8, 3)).unwrap();
            terminal
                .draw(|frame| {
                    frame.render_widget(
                        Block::default().style(Style::default().fg(BASE[3]).bg(BASE[0])),
                        frame.area(),
                    );
                    frame.buffer_mut()[(1, 1)].fg = Color::Indexed(2);
                    frame.buffer_mut()[(1, 1)].bg = BASE[0];
                    theme.apply(frame, Rect::new(0, 0, 4, 3), Some(Rect::new(1, 1, 2, 1)));
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(0, 0)].bg, theme.palette()[0]);
            assert_eq!(buffer[(0, 0)].fg, theme.palette()[3]);
            assert_eq!(buffer[(1, 1)].fg, Color::Indexed(2));
            assert_eq!(buffer[(1, 1)].bg, BASE[0]);
            assert_eq!(buffer[(4, 0)].bg, BASE[0]);
        }
    }
}

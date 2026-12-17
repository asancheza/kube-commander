use ratatui::{Frame, layout::Rect, style::Color};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum Theme {
    #[default]
    Dark,
    Light,
    Dracula,
    Gruvbox,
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
    pub const ALL: [Self; 4] = [Self::Dark, Self::Light, Self::Dracula, Self::Gruvbox];

    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::Dracula => "Dracula",
            Self::Gruvbox => "Gruvbox",
        }
    }

    fn palette(self) -> [Color; 12] {
        let colors = match self {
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
        for theme in Theme::ALL.into_iter().skip(1) {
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
}

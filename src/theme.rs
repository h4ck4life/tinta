//! Visual presets, including the Pele-style diagram restyling for Mermaid diagrams.

use rune::{Color, TextStyle, oklch};
use rune_kit::Kit;
use rune_kit::mermaid::{self, DiagramStyle};

/// Named colour presets for the diagram studio. `Default` follows the active UI theme.
pub const DIAGRAM_PRESETS: &[&str] = &["Default", "Paper", "Ocean", "Forest", "Sunset"];

/// The Mermaid diagram style for a preset. Colours are independent of the app theme except for
/// `Default`, so a Paper diagram stays light on a dark UI and vice versa.
pub fn diagram_style(k: &Kit, preset: usize, font_size: f32) -> DiagramStyle {
    let md = rune_kit::MarkdownStyle::from_kit(k);
    let mut s = mermaid::diagram_style(&md).min_scale(0.4);
    let font_size = if font_size.is_finite() { font_size.clamp(8.0, 32.0) } else { 13.0 };
    s.font = TextStyle::new(font_size, 500.0).lh((font_size * 1.38).round());
    s.max_width = 2400.0;
    match preset {
        1 => {
            // Warm paper, like a printed handbook diagram.
            s.surface = oklch(0.972, 0.012, 90.0);
            s.surface_border = oklch(0.86, 0.03, 85.0);
            s.node_fill = oklch(0.997, 0.004, 90.0);
            s.node_border = oklch(0.71, 0.06, 75.0);
            s.line = oklch(0.46, 0.05, 70.0);
            s.text = oklch(0.27, 0.025, 70.0);
            s.muted = oklch(0.46, 0.02, 70.0);
            s.cluster_fill = oklch(0.9, 0.032, 88.0).alpha(0.55);
            s.note_fill = oklch(0.945, 0.075, 95.0);
            s.note_border = oklch(0.78, 0.09, 88.0);
        }
        2 => {
            // Deep ocean: navy cards with bright cyan edges.
            s.surface = oklch(0.2, 0.04, 252.0);
            s.surface_border = oklch(0.36, 0.07, 250.0);
            s.node_fill = oklch(0.25, 0.055, 250.0);
            s.node_border = oklch(0.58, 0.12, 240.0);
            s.line = oklch(0.74, 0.12, 232.0);
            s.text = oklch(0.94, 0.02, 240.0);
            s.muted = oklch(0.74, 0.04, 240.0);
            s.cluster_fill = oklch(0.32, 0.06, 250.0).alpha(0.6);
            s.note_fill = oklch(0.34, 0.08, 210.0);
            s.note_border = oklch(0.62, 0.1, 215.0);
        }
        3 => {
            // Forest: dark moss with leaf-green line work.
            s.surface = oklch(0.2, 0.03, 155.0);
            s.surface_border = oklch(0.36, 0.05, 155.0);
            s.node_fill = oklch(0.25, 0.04, 155.0);
            s.node_border = oklch(0.58, 0.09, 150.0);
            s.line = oklch(0.76, 0.1, 145.0);
            s.text = oklch(0.95, 0.02, 140.0);
            s.muted = oklch(0.76, 0.035, 145.0);
            s.cluster_fill = oklch(0.33, 0.05, 155.0).alpha(0.6);
            s.note_fill = oklch(0.35, 0.06, 120.0);
            s.note_border = oklch(0.64, 0.09, 120.0);
        }
        4 => {
            // Sunset: plum surfaces with coral highlights.
            s.surface = oklch(0.23, 0.045, 340.0);
            s.surface_border = oklch(0.4, 0.075, 345.0);
            s.node_fill = oklch(0.28, 0.06, 345.0);
            s.node_border = oklch(0.64, 0.13, 25.0);
            s.line = oklch(0.8, 0.13, 55.0);
            s.text = oklch(0.96, 0.02, 60.0);
            s.muted = oklch(0.8, 0.045, 50.0);
            s.cluster_fill = oklch(0.36, 0.07, 340.0).alpha(0.6);
            s.note_fill = oklch(0.38, 0.1, 70.0);
            s.note_border = oklch(0.68, 0.12, 70.0);
        }
        _ => {}
    }
    s
}

/// Renders `src` to a standalone SVG document string with the chosen preset.
pub fn render_svg(k: &Kit, preset: usize, src: &str) -> Result<String, String> {
    let style = diagram_style(k, preset, 13.0);
    mermaid::try_render_svg_bare(src, &style).map_err(|e| e.to_string())
}

/// Unused colour helper kept so alpha tints stay one expression.
#[allow(dead_code)]
pub fn tint(c: Color, a: f32) -> Color {
    c.alpha(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_renders_svg_for_a_flowchart() {
        let k = Kit::neutral(true);
        let src = "flowchart LR\n  Open[Open folder] --> Edit[Edit file]\n";
        for (i, name) in DIAGRAM_PRESETS.iter().enumerate() {
            let svg = render_svg(&k, i, src).unwrap_or_else(|e| panic!("{name} failed: {e}"));
            assert!(svg.contains("<svg"), "{name}: svg root");
            assert!(svg.contains("Open folder"), "{name}: node label");
        }
        assert!(render_svg(&k, 0, "not a diagram").is_err());
    }
}

//! Offline LaTeX math layout used by the Markdown renderer.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

use gpui_kit::{Image, ImageFormat};
use latex_rust::{Color, MathFont, MathStyle, SvgOptions, layout, parse, render_svg};

/// Dimensions are in em units; the caller scales them to the surrounding text.
pub(super) struct Formula {
    svg: String,
    pub width: f32,
    pub height: f32,
    pub baseline: f32,
    images: Mutex<HashMap<[u8; 3], Arc<Image>>>,
}

impl Formula {
    pub fn image(&self, rgb: [u8; 3]) -> Arc<Image> {
        let mut images = self
            .images
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(image) = images.get(&rgb) {
            return image.clone();
        }
        let color = format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
        let svg = self.svg.replacen("#010203", &color, 1);
        let image = Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes()));
        if images.len() >= 8 {
            images.clear();
        }
        images.insert(rgb, image.clone());
        image
    }
}

pub(super) fn render(source: &str, display: bool) -> Option<Formula> {
    // Formula text comes from model output. Bound the work and the resulting
    // layout before asking the UI to allocate an image.
    if source.is_empty() || source.len() > 2048 {
        return None;
    }
    static FONT: OnceLock<Option<MathFont>> = OnceLock::new();
    let font = FONT
        .get_or_init(|| MathFont::stix_two_math().ok())
        .as_ref()?;
    let ast = parse(source).ok()?;
    let style = if display {
        MathStyle::Display
    } else {
        MathStyle::Text
    };
    let layout = layout(&ast, font, style).ok()?;
    let width = f32::from_bits(layout.width.to_ieee32_bits());
    let baseline = f32::from_bits(layout.height.to_ieee32_bits());
    let depth = f32::from_bits(layout.depth.to_ieee32_bits());
    let height = baseline + depth;
    if !width.is_finite()
        || !height.is_finite()
        || !baseline.is_finite()
        || width <= 0.
        || height <= 0.
        || width > 256.
        || height > 64.
        || baseline < 0.
        || depth < 0.
    {
        return None;
    }
    let options = SvgOptions {
        // The renderer sets one inherited fill on the outer group. Recolor just
        // that group per theme, leaving explicit LaTeX colors intact.
        color: Color::rgb(1, 2, 3),
        display,
        ..SvgOptions::new()
    };
    let svg = render_svg(&layout, font, &options).ok()?;
    Some(Formula {
        svg,
        width,
        height,
        baseline,
        images: Mutex::new(HashMap::new()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_fraction_and_falls_back_for_invalid_math() {
        let formula = render(r"\frac{1}{2} + x^2", false).unwrap();
        assert!(formula.svg.contains("<path"));
        let light = formula.image([240, 241, 242]);
        assert!(
            std::str::from_utf8(&light.bytes)
                .unwrap()
                .contains("#f0f1f2")
        );
        assert!(formula.width > 0. && formula.height > 0.);
        assert!(formula.baseline <= formula.height);
        assert!(render(r"\unknowncommand", false).is_none());
        assert!(render(&"x".repeat(2049), false).is_none());
    }
}

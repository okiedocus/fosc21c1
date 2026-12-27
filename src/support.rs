//! The button to support the project on Ko-fi.

const URL: &str = "https://ko-fi.com/okiedocus";
const BADGE: &[u8] = include_bytes!("../assets/support_me_on_kofi_badge_blue.png");
/// In points; the height follows.
const WIDTH: f32 = 130.0;
/// Of the panel with the button, in points. When it is not known in the first frame, the
/// left panel sticks out below the window, and other panels get a wrong height.
pub const PANEL_HEIGHT: f32 = 85.0;

#[derive(Default)]
pub struct Button {
    texture: Option<egui::TextureHandle>,
}

impl Button {
    /// In the middle of the available width
    pub fn show(&mut self, ui: &mut egui::Ui) {
        let texture = self.texture.get_or_insert_with(|| {
            let pixels = WIDTH * ui.ctx().pixels_per_point();
            ui.ctx().load_texture("ko-fi", badge(pixels), egui::TextureOptions::LINEAR)
        });
        let size = texture.size_vec2() * (WIDTH / texture.size_vec2().x);
        let image = egui::Image::new((texture.id(), size)).sense(egui::Sense::click());
        let clicked = ui
            .vertical_centered(|ui| ui.add(image))
            .inner
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(URL)
            .clicked();
        if clicked {
            ui.ctx().open_url(egui::OpenUrl::new_tab(URL));
        }
    }
}

/// At least `width` pixels wide, but not much more: the graphics card makes a rough
/// picture of one that is much too large.
fn badge(width: f32) -> egui::ColorImage {
    let mut reader = png::Decoder::new(std::io::Cursor::new(BADGE)).read_info().expect("part of the program");
    let mut data = vec![0; reader.output_buffer_size().expect("small")];
    let info = reader.next_frame(&mut data).expect("part of the program");
    let size = [info.width as usize, info.height as usize];
    let full = egui::ColorImage::from_rgba_unmultiplied(size, &data[..info.buffer_size()]);

    let factor = ((size[0] as f32 / width) as usize).max(1);
    let small = size.map(|s| s / factor);
    let pixels = (0..small[0] * small[1])
        .map(|i| {
            let (left, top) = (i % small[0] * factor, i / small[0] * factor);
            let mut sum = [0; 4];
            for y in top..top + factor {
                for pixel in &full.pixels[y * size[0] + left..][..factor] {
                    sum.iter_mut().zip(pixel.to_array()).for_each(|(s, v)| *s += usize::from(v));
                }
            }
            let [r, g, b, a] = sum.map(|s| (s / (factor * factor)) as u8);
            egui::Color32::from_rgba_premultiplied(r, g, b, a)
        })
        .collect();
    egui::ColorImage::new(small, pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_at_any_size() {
        for (width, expected) in [(130.0, [134, 71]), (195.0, [224, 118]), (260.0, [336, 178]), (900.0, [672, 356])] {
            let image = badge(width);
            assert_eq!(image.size, expected);
            assert_eq!(image.pixels[0].a(), 0); // round corner
            let edge = image.pixels[expected[0] * (expected[1] / 2) + 3];
            assert!(edge.a() == 255 && edge.b() > edge.r(), "{edge:?}"); // blue
        }
    }
}

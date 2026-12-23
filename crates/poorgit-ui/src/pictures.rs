//! The images in the text of pull requests: loaded once text with them is shown, then fitted to
//! the cells they take there (`docs/contributing/internals/pull-requests.md`).

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Result, ensure};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use image::imageops::{self, FilterType};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage};
use poorgit_term::Image;
use ratatui::style::{Color, Style};
use ratatui::text::Line;

/// The longest side of an image that is drawn, as one may take any amount of memory to decode.
const MAX_SIDE: u32 = 16_384;
/// How many are loaded at once: each takes two requests.
const LOADING_AT_ONCE: usize = 4;
/// How many fitted images are kept, those in view aside.
const KEPT: usize = 32;
/// The most data that one command of the kitty graphics protocol holds.
const CHUNK: usize = 4096;

/// Width then height, in pixels.
pub type Pixels = (u32, u32);

#[derive(Default)]
pub struct Pictures {
    /// The size of a cell, if the terminal draws images.
    pub cell: Option<Pixels>,
    by_url: HashMap<String, State>,
    /// Those being fitted have none yet.
    fitted: HashMap<Fit, Option<Image>>,
}

enum State {
    Loading,
    /// It couldn't be loaded, or isn't an image that can be drawn, so its description shows.
    Failed,
    Loaded {
        file: Arc<[u8]>,
        size: Pixels,
    },
}

/// The cells an image is drawn in.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Fit {
    url: String,
    cell: Pixels,
    /// The size it is drawn at.
    size: Pixels,
}

/// An image to fit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fitting {
    pub fit: Fit,
    file: Arc<[u8]>,
}

impl Pictures {
    /// The cells to draw the image at `url` in, at most as large as `columns` by `rows` and as its
    /// own pixels, once it is loaded.
    pub fn fit(&self, url: &str, columns: usize, rows: usize) -> Option<Fit> {
        let (cell, Some(State::Loaded { size, .. })) = (self.cell?, self.by_url.get(url)) else {
            return None;
        };
        let room = |cells: usize, cell: u32| {
            let cells = u32::try_from(cells.clamp(1, DIACRITICS.len())).unwrap_or(1);
            f64::from(cells * cell)
        };
        let scale = (room(columns, cell.0) / f64::from(size.0))
            .min(room(rows, cell.1) / f64::from(size.1))
            .min(1.0);
        let scaled = |side: u32| ((f64::from(side) * scale) as u32).max(1);
        Some(Fit {
            url: url.to_owned(),
            cell,
            size: (scaled(size.0), scaled(size.1)),
        })
    }

    /// Those of `urls` to load now.
    pub fn start_loading(&mut self, urls: impl IntoIterator<Item = Rc<str>>) -> Vec<String> {
        if self.cell.is_none() {
            return Vec::new();
        }
        let loading = |state: &&State| matches!(state, State::Loading);
        let mut room = LOADING_AT_ONCE.saturating_sub(self.by_url.values().filter(loading).count());
        let mut started = Vec::new();
        for url in urls {
            if room > 0 && !self.by_url.contains_key(url.as_ref()) {
                self.by_url.insert(url.to_string(), State::Loading);
                started.push(url.to_string());
                room -= 1;
            }
        }
        started
    }

    pub fn loaded(&mut self, url: String, file: Result<Vec<u8>, String>) {
        let size = file.as_deref().ok().and_then(|file| size(file).ok());
        let state = match (file, size) {
            (Ok(file), Some(size)) => State::Loaded {
                file: file.into(),
                size,
            },
            _ => State::Failed,
        };
        self.by_url.insert(url, state);
    }

    /// Has those that couldn't be loaded tried again.
    pub fn retry(&mut self) {
        self.by_url
            .retain(|_, state| !matches!(state, State::Failed));
    }

    /// What to fit now for `in_view`.
    pub fn start_fitting(&mut self, in_view: &[Fit]) -> Vec<Fitting> {
        if self.fitted.len() > KEPT {
            self.fitted.retain(|fit, _| in_view.contains(fit));
        }
        let mut started = Vec::new();
        for fit in in_view {
            if let Some(State::Loaded { file, .. }) = self.by_url.get(&fit.url)
                && !self.fitted.contains_key(fit)
            {
                self.fitted.insert(fit.clone(), None);
                started.push(Fitting {
                    fit: fit.clone(),
                    file: file.clone(),
                });
            }
        }
        started
    }

    pub fn fitted(&mut self, fit: Fit, image: Result<Image, String>) {
        match image {
            Ok(image) => {
                self.fitted.insert(fit, Some(image));
            }
            Err(_) => {
                self.fitted.remove(&fit);
                self.by_url.insert(fit.url, State::Failed);
            }
        }
    }

    /// What draws `fit` in the terminal, once it is made.
    pub fn image(&self, fit: &Fit) -> Option<&Image> {
        self.fitted.get(fit)?.as_ref()
    }
}

impl Fit {
    fn columns(&self) -> u32 {
        self.size.0.div_ceil(self.cell.0)
    }

    fn rows(&self) -> u32 {
        self.size.1.div_ceil(self.cell.1)
    }

    /// What its cells name it by, as a colour.
    fn id(&self) -> u32 {
        let mut hasher = DefaultHasher::new();
        self.hash(&mut hasher);
        (hasher.finish() as u32 & 0xff_ffff).max(1)
    }

    /// The rows of cells that the terminal draws it in.
    pub fn lines(&self) -> Vec<Line<'static>> {
        let style = Style::new().fg(Color::from_u32(self.id()));
        DIACRITICS
            .iter()
            .take(self.rows() as usize)
            .map(|&row| {
                let columns = DIACRITICS.iter().take(self.columns() as usize);
                let cells = columns.flat_map(|&column| [PLACEHOLDER, row, column]);
                Line::styled(cells.collect::<String>(), style)
            })
            .collect()
    }
}

impl Fitting {
    /// The image as the terminal is sent it, at a whole number of pixels for each cell, as a cell
    /// with part of one has a seam at its edge.
    pub fn run(&self) -> Result<Image> {
        let Fit { cell, size, .. } = self.fit;
        let (decoder, orientation) = decoder(&self.file)?;
        let mut image = DynamicImage::from_decoder(decoder)?;
        image.apply_orientation(orientation);
        if (image.width(), image.height()) != size {
            image = image.resize_exact(size.0, size.1, FilterType::Triangle);
        }
        let (columns, rows) = (self.fit.columns(), self.fit.rows());
        let mut cells = RgbaImage::new(columns * cell.0, rows * cell.1);
        imageops::replace(&mut cells, &image.into_rgba8(), 0, 0);
        let mut png = Vec::new();
        cells.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)?;
        let data = STANDARD.encode(png);
        let id = self.fit.id();
        let mut commands = Vec::new();
        let mut rest = data.as_str();
        while !rest.is_empty() {
            let (chunk, after) = rest.split_at(CHUNK.min(rest.len()));
            let more = u8::from(!after.is_empty());
            let control = if commands.is_empty() {
                format!("a=T,U=1,f=100,q=2,i={id},c={columns},r={rows},m={more}")
            } else {
                format!("m={more},q=2")
            };
            commands.extend_from_slice(format!("\x1b_G{control};{chunk}\x1b\\").as_bytes());
            rest = after;
        }
        Ok(Image { id, commands })
    }
}

/// The size of the image in `file` as it is shown.
fn size(file: &[u8]) -> Result<Pixels> {
    let (decoder, orientation) = decoder(file)?;
    let (width, height) = decoder.dimensions();
    ensure!(width > 0 && height > 0, "the image is empty");
    let is_turned = matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    );
    Ok(if is_turned {
        (height, width)
    } else {
        (width, height)
    })
}

/// A decoder of the image in `file`, and how to turn it: a phone stores a portrait photo sideways.
fn decoder(file: &[u8]) -> Result<(impl ImageDecoder + '_, Orientation)> {
    let mut reader = ImageReader::new(Cursor::new(file)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation()?;
    Ok((decoder, orientation))
}

/// The character of a cell that shows part of an image.
const PLACEHOLDER: char = '\u{10EEEE}';

/// Kitty's row and column numbers for placeholder cells, in order
/// (`gen/rowcolumn-diacritics.txt` in kitty).
const DIACRITICS: [char; 297] = [
    '\u{0305}',
    '\u{030D}',
    '\u{030E}',
    '\u{0310}',
    '\u{0312}',
    '\u{033D}',
    '\u{033E}',
    '\u{033F}',
    '\u{0346}',
    '\u{034A}',
    '\u{034B}',
    '\u{034C}',
    '\u{0350}',
    '\u{0351}',
    '\u{0352}',
    '\u{0357}',
    '\u{035B}',
    '\u{0363}',
    '\u{0364}',
    '\u{0365}',
    '\u{0366}',
    '\u{0367}',
    '\u{0368}',
    '\u{0369}',
    '\u{036A}',
    '\u{036B}',
    '\u{036C}',
    '\u{036D}',
    '\u{036E}',
    '\u{036F}',
    '\u{0483}',
    '\u{0484}',
    '\u{0485}',
    '\u{0486}',
    '\u{0487}',
    '\u{0592}',
    '\u{0593}',
    '\u{0594}',
    '\u{0595}',
    '\u{0597}',
    '\u{0598}',
    '\u{0599}',
    '\u{059C}',
    '\u{059D}',
    '\u{059E}',
    '\u{059F}',
    '\u{05A0}',
    '\u{05A1}',
    '\u{05A8}',
    '\u{05A9}',
    '\u{05AB}',
    '\u{05AC}',
    '\u{05AF}',
    '\u{05C4}',
    '\u{0610}',
    '\u{0611}',
    '\u{0612}',
    '\u{0613}',
    '\u{0614}',
    '\u{0615}',
    '\u{0616}',
    '\u{0617}',
    '\u{0657}',
    '\u{0658}',
    '\u{0659}',
    '\u{065A}',
    '\u{065B}',
    '\u{065D}',
    '\u{065E}',
    '\u{06D6}',
    '\u{06D7}',
    '\u{06D8}',
    '\u{06D9}',
    '\u{06DA}',
    '\u{06DB}',
    '\u{06DC}',
    '\u{06DF}',
    '\u{06E0}',
    '\u{06E1}',
    '\u{06E2}',
    '\u{06E4}',
    '\u{06E7}',
    '\u{06E8}',
    '\u{06EB}',
    '\u{06EC}',
    '\u{0730}',
    '\u{0732}',
    '\u{0733}',
    '\u{0735}',
    '\u{0736}',
    '\u{073A}',
    '\u{073D}',
    '\u{073F}',
    '\u{0740}',
    '\u{0741}',
    '\u{0743}',
    '\u{0745}',
    '\u{0747}',
    '\u{0749}',
    '\u{074A}',
    '\u{07EB}',
    '\u{07EC}',
    '\u{07ED}',
    '\u{07EE}',
    '\u{07EF}',
    '\u{07F0}',
    '\u{07F1}',
    '\u{07F3}',
    '\u{0816}',
    '\u{0817}',
    '\u{0818}',
    '\u{0819}',
    '\u{081B}',
    '\u{081C}',
    '\u{081D}',
    '\u{081E}',
    '\u{081F}',
    '\u{0820}',
    '\u{0821}',
    '\u{0822}',
    '\u{0823}',
    '\u{0825}',
    '\u{0826}',
    '\u{0827}',
    '\u{0829}',
    '\u{082A}',
    '\u{082B}',
    '\u{082C}',
    '\u{082D}',
    '\u{0951}',
    '\u{0953}',
    '\u{0954}',
    '\u{0F82}',
    '\u{0F83}',
    '\u{0F86}',
    '\u{0F87}',
    '\u{135D}',
    '\u{135E}',
    '\u{135F}',
    '\u{17DD}',
    '\u{193A}',
    '\u{1A17}',
    '\u{1A75}',
    '\u{1A76}',
    '\u{1A77}',
    '\u{1A78}',
    '\u{1A79}',
    '\u{1A7A}',
    '\u{1A7B}',
    '\u{1A7C}',
    '\u{1B6B}',
    '\u{1B6D}',
    '\u{1B6E}',
    '\u{1B6F}',
    '\u{1B70}',
    '\u{1B71}',
    '\u{1B72}',
    '\u{1B73}',
    '\u{1CD0}',
    '\u{1CD1}',
    '\u{1CD2}',
    '\u{1CDA}',
    '\u{1CDB}',
    '\u{1CE0}',
    '\u{1DC0}',
    '\u{1DC1}',
    '\u{1DC3}',
    '\u{1DC4}',
    '\u{1DC5}',
    '\u{1DC6}',
    '\u{1DC7}',
    '\u{1DC8}',
    '\u{1DC9}',
    '\u{1DCB}',
    '\u{1DCC}',
    '\u{1DD1}',
    '\u{1DD2}',
    '\u{1DD3}',
    '\u{1DD4}',
    '\u{1DD5}',
    '\u{1DD6}',
    '\u{1DD7}',
    '\u{1DD8}',
    '\u{1DD9}',
    '\u{1DDA}',
    '\u{1DDB}',
    '\u{1DDC}',
    '\u{1DDD}',
    '\u{1DDE}',
    '\u{1DDF}',
    '\u{1DE0}',
    '\u{1DE1}',
    '\u{1DE2}',
    '\u{1DE3}',
    '\u{1DE4}',
    '\u{1DE5}',
    '\u{1DE6}',
    '\u{1DFE}',
    '\u{20D0}',
    '\u{20D1}',
    '\u{20D4}',
    '\u{20D5}',
    '\u{20D6}',
    '\u{20D7}',
    '\u{20DB}',
    '\u{20DC}',
    '\u{20E1}',
    '\u{20E7}',
    '\u{20E9}',
    '\u{20F0}',
    '\u{2CEF}',
    '\u{2CF0}',
    '\u{2CF1}',
    '\u{2DE0}',
    '\u{2DE1}',
    '\u{2DE2}',
    '\u{2DE3}',
    '\u{2DE4}',
    '\u{2DE5}',
    '\u{2DE6}',
    '\u{2DE7}',
    '\u{2DE8}',
    '\u{2DE9}',
    '\u{2DEA}',
    '\u{2DEB}',
    '\u{2DEC}',
    '\u{2DED}',
    '\u{2DEE}',
    '\u{2DEF}',
    '\u{2DF0}',
    '\u{2DF1}',
    '\u{2DF2}',
    '\u{2DF3}',
    '\u{2DF4}',
    '\u{2DF5}',
    '\u{2DF6}',
    '\u{2DF7}',
    '\u{2DF8}',
    '\u{2DF9}',
    '\u{2DFA}',
    '\u{2DFB}',
    '\u{2DFC}',
    '\u{2DFD}',
    '\u{2DFE}',
    '\u{2DFF}',
    '\u{A66F}',
    '\u{A67C}',
    '\u{A67D}',
    '\u{A6F0}',
    '\u{A6F1}',
    '\u{A8E0}',
    '\u{A8E1}',
    '\u{A8E2}',
    '\u{A8E3}',
    '\u{A8E4}',
    '\u{A8E5}',
    '\u{A8E6}',
    '\u{A8E7}',
    '\u{A8E8}',
    '\u{A8E9}',
    '\u{A8EA}',
    '\u{A8EB}',
    '\u{A8EC}',
    '\u{A8ED}',
    '\u{A8EE}',
    '\u{A8EF}',
    '\u{A8F0}',
    '\u{A8F1}',
    '\u{AAB0}',
    '\u{AAB2}',
    '\u{AAB3}',
    '\u{AAB7}',
    '\u{AAB8}',
    '\u{AABE}',
    '\u{AABF}',
    '\u{AAC1}',
    '\u{FE20}',
    '\u{FE21}',
    '\u{FE22}',
    '\u{FE23}',
    '\u{FE24}',
    '\u{FE25}',
    '\u{FE26}',
    '\u{10A0F}',
    '\u{10A38}',
    '\u{1D185}',
    '\u{1D186}',
    '\u{1D187}',
    '\u{1D188}',
    '\u{1D189}',
    '\u{1D1AA}',
    '\u{1D1AB}',
    '\u{1D1AC}',
    '\u{1D1AD}',
    '\u{1D242}',
    '\u{1D243}',
    '\u{1D244}',
];

#[cfg(test)]
pub mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    pub fn png(width: u32, height: u32) -> Result<Vec<u8>> {
        let mut file = Vec::new();
        RgbaImage::new(width, height).write_to(&mut Cursor::new(&mut file), ImageFormat::Png)?;
        Ok(file)
    }

    /// With an image of 100 by 40 pixels at `url`, in cells of 10 by 20.
    pub fn pictures(url: &str) -> Result<Pictures> {
        let mut pictures = Pictures {
            cell: Some((10, 20)),
            ..Pictures::default()
        };
        pictures.loaded(url.into(), Ok(png(100, 40)?));
        Ok(pictures)
    }

    #[test]
    fn an_image_keeps_its_shape_and_never_grows() -> Result<()> {
        let pictures = pictures("a")?;
        for (room, size, cells) in [
            ((80, 40), (100, 40), (10, 2)),
            ((5, 40), (50, 20), (5, 1)),
            ((80, 1), (50, 20), (5, 1)),
            ((3, 40), (30, 12), (3, 1)),
        ] {
            let fit = pictures.fit("a", room.0, room.1);
            let shown = fit.map(|fit| (fit.size, (fit.columns(), fit.rows())));
            assert_eq!(shown, Some((size, cells)), "{room:?}");
        }
        assert_eq!(pictures.fit("b", 80, 40), None);
        Ok(())
    }

    #[test]
    fn the_cells_and_the_commands_of_an_image_agree() -> Result<()> {
        let mut pictures = pictures("a")?;
        let fit = pictures.fit("a", 80, 40).unwrap_or_else(|| panic!());
        let lines = fit.lines();
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|line| line.width() == 10));

        let fitting = pictures.start_fitting(std::slice::from_ref(&fit));
        assert_eq!(pictures.start_fitting(std::slice::from_ref(&fit)), []);
        let image = fitting[0].run()?;
        let id = image.id;
        assert_eq!(lines[0].style.fg, Some(Color::from_u32(id)));
        let commands = String::from_utf8(image.commands.clone())?;
        let start = format!("\x1b_Ga=T,U=1,f=100,q=2,i={id},c=10,r=2,m=0;");
        assert!(commands.starts_with(&start), "{commands:?}");
        assert_eq!(pictures.image(&fit), None);
        pictures.fitted(fit.clone(), Ok(image.clone()));
        assert_eq!(pictures.image(&fit), Some(&image));
        Ok(())
    }

    #[test]
    fn a_large_image_is_sent_in_chunks() -> Result<()> {
        let noise = RgbaImage::from_fn(100, 40, |x, y| {
            let value = x.wrapping_mul(2_654_435_761).wrapping_add(y * 40_503) >> 3;
            image::Rgba([value as u8, (value >> 8) as u8, (value >> 16) as u8, 255])
        });
        let mut file = Vec::new();
        noise.write_to(&mut Cursor::new(&mut file), ImageFormat::Png)?;
        let mut pictures = pictures("a")?;
        pictures.loaded("a".into(), Ok(file));
        let fit = pictures.fit("a", 80, 40).unwrap_or_else(|| panic!());
        let commands = pictures.start_fitting(&[fit])[0].run()?.commands;
        let commands = String::from_utf8(commands)?;
        let commands: Vec<_> = commands.split_terminator("\x1b\\").collect();
        assert!(commands.len() > 1);
        for (index, command) in commands.iter().enumerate() {
            let (control, data) = command.split_once(';').unwrap_or_default();
            assert!(data.len() <= CHUNK);
            let more = u8::from(index + 1 < commands.len());
            assert!(control.contains(&format!("m={more}")), "{control:?}");
        }
        Ok(())
    }

    #[test]
    fn loads_a_few_images_at_a_time_and_each_once() {
        let urls = || ["a", "b", "c", "d", "e", "a"].map(Rc::from);
        assert_eq!(Pictures::default().start_loading(urls()), [""; 0]);
        let mut pictures = Pictures {
            cell: Some((10, 20)),
            ..Pictures::default()
        };
        assert_eq!(pictures.start_loading(urls()), ["a", "b", "c", "d"]);
        assert_eq!(pictures.start_loading(urls()), [""; 0]);
        pictures.loaded("a".into(), Ok(b"<svg/>".to_vec()));
        assert_eq!(pictures.start_loading(urls()), ["e"]);
        pictures.loaded("b".into(), Err("offline".into()));
        assert_eq!(pictures.start_loading(urls()), [""; 0]);
        pictures.retry();
        assert_eq!(pictures.start_loading(urls()), ["a"]);
    }
}

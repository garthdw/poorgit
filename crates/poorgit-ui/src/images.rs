//! The images of the diffs on screen, in the terminal's memory. Drawing a diff's placeholder cells
//! shows them, so they are only sent and freed here.

use std::collections::HashSet;
use std::io::{self, Write};

use poorgit_term::Image;

/// The ids of the images the terminal has from us.
#[derive(Default)]
pub struct Images(HashSet<u32>);

impl Images {
    /// Sends those of `shown` that the terminal doesn't have.
    pub fn send<'a>(
        &mut self,
        terminal: &mut impl Write,
        shown: impl IntoIterator<Item = &'a Image>,
    ) -> io::Result<()> {
        for image in shown {
            if self.0.insert(image.id) {
                terminal.write_all(&image.commands)?;
            }
        }
        terminal.flush()
    }

    /// Frees the images the terminal has that aren't in `shown`.
    pub fn free_others<'a>(
        &mut self,
        terminal: &mut impl Write,
        shown: impl IntoIterator<Item = &'a Image>,
    ) -> io::Result<()> {
        let shown: HashSet<u32> = shown.into_iter().map(|image| image.id).collect();
        for id in self.0.extract_if(|id| !shown.contains(id)) {
            write!(terminal, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\")?;
        }
        terminal.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use pretty_assertions::assert_eq;

    fn image(id: u32) -> Image {
        Image {
            id,
            commands: format!("<{id}>").into_bytes(),
        }
    }

    #[test]
    fn sends_an_image_once_while_it_is_shown() -> Result<()> {
        let mut images = Images::default();
        let mut written = Vec::new();
        let shown = [image(1), image(2), image(1)];
        for _ in 0..2 {
            images.send(&mut written, &shown)?;
            images.free_others(&mut written, &shown)?;
        }
        assert_eq!(String::from_utf8(written)?, "<1><2>");
        Ok(())
    }

    #[test]
    fn frees_an_image_no_longer_shown_and_sends_it_again() -> Result<()> {
        let mut images = Images::default();
        let mut written = Vec::new();
        images.send(&mut written, &[image(1), image(2)])?;
        written.clear();
        images.free_others(&mut written, &[image(2)])?;
        images.send(&mut written, &[image(1), image(2)])?;
        assert_eq!(
            String::from_utf8(written)?,
            "\x1b_Ga=d,d=I,i=1,q=2\x1b\\<1>"
        );
        Ok(())
    }
}

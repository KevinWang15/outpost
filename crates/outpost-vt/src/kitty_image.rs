//! Direct Kitty graphics PNG placement state machine (`APC _G`).
//!
//! Generic over the decoded payload `T` so `outpost-vt` has zero GUI/image-decoding dependency
//! while Desktop plugs in its GPU `RenderImage` state.

use std::collections::VecDeque;

pub const MAX_KITTY_IMAGES: usize = 16;
pub const MAX_KITTY_ENCODED_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_KITTY_PIXELS: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KittyPosition {
    pub col: usize,
    pub row: usize,
    pub alternate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KittyPlacement {
    pub position: KittyPosition,
    pub cols: usize,
    pub rows: usize,
}

struct Transmission {
    id: u32,
    placement: KittyPlacement,
    encoded: Vec<u8>,
}

struct ImageEntry<T> {
    id: u32,
    revision: u64,
    placement: Option<KittyPlacement>,
    pixels: Option<T>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KittyDecode {
    pub id: u32,
    pub revision: u64,
    pub encoded: Vec<u8>,
}

pub struct KittyImages<T> {
    transmission: Option<Transmission>,
    images: VecDeque<ImageEntry<T>>,
    revision: u64,
}

impl<T> Default for KittyImages<T> {
    fn default() -> Self {
        Self { transmission: None, images: VecDeque::new(), revision: 0 }
    }
}

impl<T> KittyImages<T> {
    pub fn feed(&mut self, frame: &[u8], position: KittyPosition) -> Option<KittyDecode> {
        let frame = std::str::from_utf8(frame).ok()?;
        let (header, payload) = frame.split_once(';').unwrap_or((frame, ""));
        let field = |key| {
            header
                .split(',')
                .filter_map(|part| part.split_once('='))
                .find_map(|(name, value)| (name == key).then_some(value))
        };
        let id = || field("i")?.parse::<u32>().ok().filter(|id| *id != 0);
        let placement = || {
            let cells = |key| {
                field(key)?.parse::<usize>().ok().filter(|n| (1..=999).contains(n))
            };
            (field("C") == Some("1") && field("U").is_none()).then_some(KittyPlacement {
                position,
                cols: cells("c")?,
                rows: cells("r")?,
            })
        };
        match field("a") {
            Some("d") => match field("d") {
                Some("i") => {
                    let id = id()?;
                    if let Some(image) = self.images.iter_mut().find(|image| image.id == id) {
                        image.placement = None;
                    }
                }
                Some("I") => {
                    let id = id()?;
                    self.images.retain(|image| image.id != id);
                }
                Some("a") => {
                    for image in &mut self.images {
                        if image
                            .placement
                            .is_some_and(|placed| placed.position.alternate == position.alternate)
                        {
                            image.placement = None;
                        }
                    }
                }
                Some("A") => self.clear(),
                _ => {}
            },
            Some("p") => {
                let id = id()?;
                let placement = placement()?;
                if let Some(image) = self.images.iter_mut().find(|image| image.id == id) {
                    image.placement = Some(placement);
                }
            }
            Some("T") => {
                self.transmission = None;
                // Only accept inline PNG bytes (never file paths on the client machine).
                if !matches!(field("t"), None | Some("d"))
                    || field("f") != Some("100")
                    || field("o").is_some()
                {
                    return None;
                }
                self.transmission = Some(Transmission {
                    id: id()?,
                    placement: placement()?,
                    encoded: Vec::new(),
                });
                return self.chunk(payload, field("m") == Some("1"));
            }
            None if field("m").is_some() => return self.chunk(payload, field("m") == Some("1")),
            _ => {}
        }
        None
    }

    fn chunk(&mut self, payload: &str, more: bool) -> Option<KittyDecode> {
        let mut transmission = self.transmission.take()?;
        if transmission.encoded.len() + payload.len() > MAX_KITTY_ENCODED_BYTES {
            return None;
        }
        transmission.encoded.extend_from_slice(payload.as_bytes());
        if more {
            self.transmission = Some(transmission);
            return None;
        }
        self.images.retain(|image| image.id != transmission.id);
        if self.images.len() == MAX_KITTY_IMAGES {
            self.images.pop_front();
        }
        self.revision = self.revision.wrapping_add(1);
        self.images.push_back(ImageEntry {
            id: transmission.id,
            revision: self.revision,
            placement: Some(transmission.placement),
            pixels: None,
        });
        Some(KittyDecode {
            id: transmission.id,
            revision: self.revision,
            encoded: transmission.encoded,
        })
    }

    pub fn decoded(&mut self, id: u32, revision: u64, loaded: T) {
        if let Some(image) =
            self.images.iter_mut().find(|image| image.id == id && image.revision == revision)
        {
            image.pixels = Some(loaded);
        }
    }

    pub fn visible(&self, alternate: bool) -> impl Iterator<Item = (KittyPlacement, &T)> {
        self.images.iter().filter_map(move |image| {
            let placement =
                image.placement.filter(|placement| placement.position.alternate == alternate)?;
            Some((placement, image.pixels.as_ref()?))
        })
    }

    pub fn clear(&mut self) {
        self.transmission = None;
        self.images.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_transmits_moves_and_deletes_a_preview() {
        let mut images = KittyImages::<&'static str>::default();
        let position = KittyPosition { col: 2, row: 3, alternate: false };
        assert!(images.feed(b"a=T,t=d,f=100,c=5,r=4,q=2,i=9,m=1,C=1;YWJj", position).is_none());
        let decode = images.feed(b"m=0,q=2;ZGVm", position).unwrap();
        assert_eq!(decode.encoded, b"YWJjZGVm");
        images.decoded(decode.id, decode.revision, "ready");
        assert_eq!(
            images.visible(false).next().unwrap().0,
            KittyPlacement { position, cols: 5, rows: 4 }
        );

        images.feed(b"a=d,d=i,i=9,q=2;", position);
        assert_eq!(images.visible(false).count(), 0);
        let moved = KittyPosition { row: 7, alternate: true, ..position };
        images.feed(b"a=p,i=9,c=5,r=4,C=1,q=2;", moved);
        assert_eq!(images.visible(false).count(), 0);
        assert_eq!(images.visible(true).next().unwrap().0.position, moved);
        images.feed(b"a=d,d=I,i=9,q=2;", moved);
        images.feed(b"a=p,i=9,c=5,r=4,C=1,q=2;", moved);
        assert_eq!(images.visible(true).count(), 0);
    }

    #[test]
    fn only_embedded_pngs_are_accepted() {
        let mut images = KittyImages::<()>::default();
        let position = KittyPosition { col: 0, row: 0, alternate: false };
        assert!(
            images
                .feed(b"a=T,t=f,f=100,c=1,r=1,i=5,C=1;L3RtcC9wcmV2aWV3LnBuZw==", position)
                .is_none()
        );
        assert!(images.feed(b"a=T,t=d,f=32,c=1,r=1,i=5,C=1;AAAA", position).is_none());
        assert!(images.images.is_empty());
    }

    #[test]
    fn kimi_direct_transmissions_and_payloadless_deletes() {
        let mut images = KittyImages::<()>::default();
        let position = KittyPosition { col: 0, row: 0, alternate: false };
        let transmit = b"a=T,f=100,q=2,C=1,c=4,r=2,i=13;YWJj";
        let decode = images.feed(transmit, position).unwrap();
        assert_eq!(decode.encoded, b"YWJj");
        images.decoded(decode.id, decode.revision, ());
        assert_eq!(images.visible(false).count(), 1);
        images.feed(b"a=d,d=a,q=2", position);
        assert_eq!(images.visible(false).count(), 0);
        images.feed(b"a=p,i=13,c=4,r=2,C=1,q=2", position);
        assert_eq!(images.visible(false).count(), 1);
        images.feed(b"a=d,d=I,i=13,q=2", position);
        assert!(images.images.is_empty());

        images.feed(transmit, position).unwrap();
        images.feed(b"a=d,d=A,q=2", position);
        assert!(images.images.is_empty());
    }
}

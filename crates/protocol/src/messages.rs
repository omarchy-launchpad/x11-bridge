//! Typed v1 payloads. Text is UTF-8 and bounded by the packet limit.
use crate::protocol::{Kind, Packet};
use std::io;

pub const CAP_CAPTURE: u32 = 1;
pub const CAP_INPUT: u32 = 2;
pub const CAP_RESIZE: u32 = 4;
pub const CAP_CLIPBOARD: u32 = 8;
pub const MAX_TEXT: usize = 4096;
/// Plain-text clipboard limit, in UTF-8 bytes.
pub const MAX_CLIPBOARD: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Motion { x: u32, y: u32 },
    Button { button: u8, pressed: bool },
    Key { keysym: u32, pressed: bool },
    ReleaseAll,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Hello {
        capabilities: u32,
    },
    Window {
        width: u32,
        height: u32,
        title: String,
    },
    Destroy,
    Frame {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    Resize {
        width: u32,
        height: u32,
    },
    Input(Input),
    Pause,
    Resume,
    Error(String),
    /// Plain UTF-8 text on the clipboard. Either side may send it.
    Clipboard(String),
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid message payload")
}
fn integer(bytes: &[u8], offset: usize) -> io::Result<u32> {
    Ok(u32::from_le_bytes(
        bytes
            .get(offset..offset + 4)
            .ok_or_else(invalid)?
            .try_into()
            .map_err(|_| invalid())?,
    ))
}
fn dimensions(bytes: &[u8]) -> io::Result<(u32, u32)> {
    let size = (integer(bytes, 0)?, integer(bytes, 4)?);
    if size.0 == 0 || size.1 == 0 || size.0 > 16384 || size.1 > 16384 {
        return Err(invalid());
    }
    Ok(size)
}
impl Message {
    /// Decode an owned packet, reusing the pixel allocation for full frames.
    pub fn from_packet(mut packet: Packet) -> io::Result<Self> {
        if packet.kind != Kind::Frame {
            return Self::decode(&packet);
        }
        let (width, height, _) = packet.frame()?;
        packet.payload.copy_within(8.., 0);
        packet.payload.truncate(packet.payload.len() - 8);
        Ok(Self::Frame {
            width,
            height,
            rgba: packet.payload,
        })
    }

    pub fn decode(packet: &Packet) -> io::Result<Self> {
        let p = &packet.payload;
        Ok(match packet.kind {
            Kind::Hello if p.len() == 4 => Self::Hello {
                capabilities: integer(p, 0)?,
            },
            Kind::Window if p.len() >= 8 && p.len() <= MAX_TEXT + 8 => {
                let (width, height) = dimensions(p)?;
                Self::Window {
                    width,
                    height,
                    title: String::from_utf8(p[8..].to_vec()).map_err(|_| invalid())?,
                }
            }
            Kind::Frame => {
                let (width, height, rgba) = packet.frame()?;
                Self::Frame {
                    width,
                    height,
                    rgba: rgba.to_vec(),
                }
            }
            Kind::Resize if p.len() == 8 => {
                let (width, height) = dimensions(p)?;
                if u64::from(width) * u64::from(height) * 4 + 8
                    > crate::protocol::MAX_PAYLOAD as u64
                {
                    return Err(invalid());
                }
                Self::Resize { width, height }
            }
            Kind::Destroy if p.is_empty() => Self::Destroy,
            Kind::Pause if p.is_empty() => Self::Pause,
            Kind::Resume if p.is_empty() => Self::Resume,
            Kind::Error if p.len() <= MAX_TEXT => {
                Self::Error(String::from_utf8(p.clone()).map_err(|_| invalid())?)
            }
            Kind::Clipboard if p.len() <= MAX_CLIPBOARD => {
                Self::Clipboard(String::from_utf8(p.clone()).map_err(|_| invalid())?)
            }
            Kind::Input => Self::Input(match p.as_slice() {
                [0, rest @ ..] if rest.len() == 8 => Input::Motion {
                    x: integer(rest, 0)?,
                    y: integer(rest, 4)?,
                },
                [1, button, pressed] if (1..=7).contains(button) && *pressed <= 1 => {
                    Input::Button {
                        button: *button,
                        pressed: *pressed == 1,
                    }
                }
                [2, pressed, rest @ ..] if *pressed <= 1 && rest.len() == 4 => Input::Key {
                    keysym: integer(rest, 0)?,
                    pressed: *pressed == 1,
                },
                [3] => Input::ReleaseAll,
                _ => return Err(invalid()),
            }),
            _ => return Err(invalid()),
        })
    }
    pub fn packet(self, generation: u64, window: u64) -> io::Result<Packet> {
        let mut payload = Vec::new();
        let kind = match self {
            Self::Hello { capabilities } => {
                payload.extend(capabilities.to_le_bytes());
                Kind::Hello
            }
            Self::Window {
                width,
                height,
                title,
            } => {
                payload.extend(width.to_le_bytes());
                payload.extend(height.to_le_bytes());
                payload.extend(title.as_bytes());
                Kind::Window
            }
            Self::Frame {
                width,
                height,
                rgba,
            } => {
                payload.extend(width.to_le_bytes());
                payload.extend(height.to_le_bytes());
                payload.extend(rgba);
                Kind::Frame
            }
            Self::Resize { width, height } => {
                payload.extend(width.to_le_bytes());
                payload.extend(height.to_le_bytes());
                Kind::Resize
            }
            Self::Destroy => Kind::Destroy,
            Self::Pause => Kind::Pause,
            Self::Resume => Kind::Resume,
            Self::Error(s) => {
                payload.extend(s.as_bytes());
                Kind::Error
            }
            Self::Clipboard(s) => {
                payload.extend(s.as_bytes());
                Kind::Clipboard
            }
            Self::Input(input) => {
                match input {
                    Input::Motion { x, y } => {
                        payload.push(0);
                        payload.extend(x.to_le_bytes());
                        payload.extend(y.to_le_bytes());
                    }
                    Input::Button { button, pressed } => {
                        payload.extend([1, button, u8::from(pressed)])
                    }
                    Input::Key { keysym, pressed } => {
                        payload.extend([2, u8::from(pressed)]);
                        payload.extend(keysym.to_le_bytes());
                    }
                    Input::ReleaseAll => payload.push(3),
                };
                Kind::Input
            }
        };
        let packet = Packet {
            kind,
            generation,
            window,
            payload,
        };
        if packet.kind != Kind::Frame {
            Self::decode(&packet)?;
        }
        packet.write(io::sink())?;
        Ok(packet)
    }
}

/// One subscription per transport. Reject stale generations and window identities.
pub struct Subscription {
    generation: u64,
    window: u64,
    alive: bool,
}
impl Subscription {
    pub fn new(generation: u64, window: u64) -> io::Result<Self> {
        if generation == 0 || window == 0 {
            return Err(invalid());
        }
        Ok(Self {
            generation,
            window,
            alive: true,
        })
    }
    pub fn accept(&mut self, packet: &Packet) -> io::Result<Message> {
        if !self.alive || packet.generation != self.generation || packet.window != self.window {
            return Err(invalid());
        }
        let message = Message::decode(packet)?;
        if message == Message::Destroy {
            self.alive = false;
        }
        Ok(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_messages_roundtrip() {
        for message in [
            Message::Hello { capabilities: 0 },
            Message::Window {
                width: 1,
                height: 1,
                title: "窓".into(),
            },
            Message::Destroy,
            Message::Frame {
                width: 1,
                height: 1,
                rgba: vec![0; 4],
            },
            Message::Pause,
            Message::Resume,
            Message::Error("failure".into()),
            Message::Clipboard(String::new()),
            Message::Clipboard("copied 文字".into()),
            Message::Input(Input::Motion { x: 12, y: 34 }),
            Message::Input(Input::Key {
                keysym: 0xff0d,
                pressed: true,
            }),
            Message::Input(Input::Button {
                button: 1,
                pressed: false,
            }),
            Message::Input(Input::ReleaseAll),
        ] {
            let packet = message.clone().packet(1, 1).unwrap();
            assert_eq!(Message::decode(&packet).unwrap(), message);
            assert_eq!(Message::from_packet(packet).unwrap(), message);
        }
    }
    #[test]
    fn rejects_stale_and_destroyed_windows() {
        let mut s = Subscription::new(1, 2).unwrap();
        assert!(s.accept(&Message::Pause.packet(2, 2).unwrap()).is_err());
        assert!(s.accept(&Message::Pause.packet(1, 3).unwrap()).is_err());
        s.accept(&Message::Destroy.packet(1, 2).unwrap()).unwrap();
        assert!(s.accept(&Message::Resume.packet(1, 2).unwrap()).is_err());
    }
    #[test]
    fn rejects_oversized_and_invalid_text() {
        assert!(
            Message::Error("x".repeat(MAX_TEXT + 1))
                .packet(1, 0)
                .is_err()
        );
        assert!(
            Message::Window {
                width: 1,
                height: 1,
                title: "x".repeat(MAX_TEXT + 1)
            }
            .packet(1, 1)
            .is_err()
        );
        assert!(
            Message::Clipboard("x".repeat(MAX_CLIPBOARD + 1))
                .packet(1, 1)
                .is_err()
        );
        assert!(
            Message::Clipboard("x".repeat(MAX_CLIPBOARD))
                .packet(1, 1)
                .is_ok()
        );
        assert!(
            Message::decode(&Packet {
                kind: Kind::Clipboard,
                generation: 1,
                window: 1,
                payload: vec![0xff]
            })
            .is_err()
        );
        assert!(
            Message::decode(&Packet {
                kind: Kind::Error,
                generation: 1,
                window: 0,
                payload: vec![255]
            })
            .is_err()
        );
    }
    #[test]
    fn rejects_malformed_input() {
        for payload in [vec![], vec![1, 0, 1], vec![1, 1, 2], vec![3, 0], vec![2, 1]] {
            assert!(
                Message::decode(&Packet {
                    kind: Kind::Input,
                    generation: 1,
                    window: 1,
                    payload
                })
                .is_err()
            );
        }
    }
}

use std::collections::HashSet;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Unknown,
    Idle,
    Working,
    Blocked,
    Done,
    Error,
}

impl Status {
    pub(super) fn alert(self) -> Option<&'static str> {
        match self {
            Self::Blocked => Some("blocked"),
            Self::Done => Some("done"),
            Self::Error => Some("error"),
            _ => None,
        }
    }
}

/// tmux encodes control bytes and backslashes as octal, even across
/// %output records. Only retain a partial OSC 7501, never pane text.
#[derive(Default)]
pub(super) struct Stream {
    packet: Vec<u8>,
    root: Status,
    dialogs: HashSet<String>,
}

const PREFIX: &[u8] = br"\033]7501;";
const ST: &[u8] = br"\033\134";
const BEL: &[u8] = br"\007";

impl Stream {
    pub(super) fn status(&self) -> Status {
        if self.dialogs.is_empty() {
            self.root
        } else {
            Status::Blocked
        }
    }

    pub(super) fn feed(&mut self, mut data: &[u8]) -> bool {
        let mut changed = false;
        while !data.is_empty() {
            if self.packet.is_empty() {
                let Some(start) = memchr::memchr(b'\\', data) else {
                    break;
                };
                data = &data[start..];
            }
            let byte = data[0];
            data = &data[1..];
            self.packet.push(byte);
            if self.packet.len() <= PREFIX.len() {
                if !PREFIX.starts_with(&self.packet) {
                    self.restart(byte);
                }
                continue;
            }
            if self.packet.ends_with(ST) || self.packet.ends_with(BEL) {
                let len = if self.packet.ends_with(ST) {
                    ST.len()
                } else {
                    BEL.len()
                };
                let end = self.packet.len() - len;
                if end >= PREFIX.len() {
                    let before = self.status();
                    let dialogs = self.dialogs.len();
                    self.apply(end);
                    changed |=
                        before != self.status() || self.dialogs.len() > dialogs;
                }
                self.packet.clear();
            } else if self.packet.len() > 512 || self.packet.ends_with(PREFIX) {
                if self.packet.ends_with(PREFIX) {
                    self.packet.truncate(PREFIX.len());
                } else {
                    self.restart(byte);
                }
            }
        }
        changed
    }

    fn restart(&mut self, byte: u8) {
        self.packet.clear();
        if byte == b'\\' {
            self.packet.push(byte);
        }
    }

    fn apply(&mut self, end: usize) {
        let Ok(payload) = std::str::from_utf8(&self.packet[PREFIX.len()..end])
        else {
            return;
        };
        let mut fields = payload.split(':').filter_map(|s| s.split_once('='));
        let Some((_, state)) = fields.clone().find(|(key, _)| *key == "state")
        else {
            return;
        };
        if let Some((_, id)) = fields.find(|(key, _)| *key == "id") {
            match state {
                "blocked" if self.dialogs.len() < 32 => {
                    self.dialogs.insert(id.to_owned());
                }
                "clear" => {
                    self.dialogs.remove(id);
                }
                _ => (),
            }
            return;
        }
        self.root = match state {
            "idle" => Status::Idle,
            "working" => Status::Working,
            "blocked" => Status::Blocked,
            "done" => Status::Done,
            "error" => Status::Error,
            "clear" => Status::Unknown,
            _ => return,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_split_preserves_status_and_ignores_literal_escape_text() {
        let input = br"\033[32mtext\033]7501;state=blocked:app=codex:kind=permission\033\134";
        for cut in 0..=input.len() {
            let mut stream = Stream::default();
            stream.feed(&input[..cut]);
            stream.feed(&input[cut..]);
            assert_eq!(stream.status(), Status::Blocked);
            assert!(!stream.feed(br"\134033]7501;state=done\134007"));
            assert!(stream.feed(br"\033]7501;state=done:app=codex\007"));
            assert_eq!(stream.status(), Status::Done);
        }
    }

    #[test]
    fn consecutive_turns_in_one_record_can_alert_twice() {
        let mut stream = Stream::default();
        assert!(stream.feed(br"\033]7501;state=done\007"));
        assert!(
            stream
                .feed(br"\033]7501;state=working\007\033]7501;state=done\007")
        );
        assert_eq!(stream.status(), Status::Done);
    }

    #[test]
    fn clear_dialog_restores_root_status() {
        let mut stream = Stream::default();
        stream.feed(
            br"\033]7501;state=working\007\033]7501;state=blocked:id=x\007",
        );
        assert!(stream.feed(
            br"\033]7501;state=blocked:id=y\007\033]7501;state=clear:id=x\007",
        ));
        assert!(!stream.feed(br"\033]7501;state=blocked:id=y\007"));
        assert_eq!(stream.status(), Status::Blocked);
        stream.feed(br"\033]7501;state=clear:id=y\007");
        assert_eq!(stream.status(), Status::Working);
        stream.feed(br"\033]7501;state=clear\033\134");
        assert_eq!(stream.status(), Status::Unknown);
    }
}

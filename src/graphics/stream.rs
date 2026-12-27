// Observe string boundaries while vte handles terminal text and controls.
#[derive(Default)]
pub struct Stream {
    state: State,
    command: Vec<u8>,
    overflow: bool,
}

#[derive(Default)]
enum State {
    #[default]
    Ground,
    Escape,
    String {
        osc: bool,
    },
    Apc,
    ApcEscape,
}

pub enum Event<'a> {
    Text(&'a [u8]),
    Graphics(&'a [u8]),
}

impl Stream {
    pub fn feed(&mut self, mut bytes: &[u8], mut emit: impl FnMut(Event<'_>)) {
        while let Some((&byte, rest)) = bytes.split_first() {
            match self.state {
                State::Ground => {
                    let end = memchr::memchr(0x1b, bytes)
                        .map_or(bytes.len(), |i| i + 1);
                    emit(Event::Text(&bytes[..end]));
                    if bytes[end - 1] == 0x1b {
                        self.state = State::Escape;
                    }
                    bytes = &bytes[end..];
                    continue;
                }
                State::Escape => {
                    self.state = match byte {
                        b'_' => {
                            self.command.clear();
                            self.overflow = false;
                            State::Apc
                        }
                        b']' => State::String { osc: true },
                        b'P' | b'X' | b'^' => State::String { osc: false },
                        0x1b => State::Escape,
                        _ => {
                            // Batch the escape introducer with its payload.
                            self.state = State::Ground;
                            continue;
                        }
                    };
                    emit(Event::Text(&bytes[..1]));
                }
                State::String { osc } => {
                    let stop = bytes.iter().position(|&b| {
                        matches!(b, 0x1b | 0x18 | 0x1a) || (osc && b == 7)
                    });
                    let Some(i) = stop else {
                        emit(Event::Text(bytes));
                        return;
                    };
                    self.state = if bytes[i] == 0x1b {
                        State::Escape
                    } else {
                        State::Ground
                    };
                    emit(Event::Text(&bytes[..=i]));
                    bytes = &bytes[i + 1..];
                    continue;
                }
                State::Apc => {
                    let end = memchr::memchr3(0x1b, 0x18, 0x1a, bytes)
                        .unwrap_or(bytes.len());
                    let take = end.min(65536 - self.command.len());
                    self.command.extend_from_slice(&bytes[..take]);
                    self.overflow |= take < end;
                    let Some((&stop, tail)) = bytes[end..].split_first() else {
                        return;
                    };
                    if stop == 0x1b {
                        self.state = State::ApcEscape;
                    } else {
                        self.state = State::Ground;
                        emit(Event::Text(&bytes[end..=end]));
                    }
                    bytes = tail;
                    continue;
                }
                State::ApcEscape => {
                    emit(Event::Text(b"\x1b"));
                    if byte == b'\\' {
                        emit(Event::Text(b"\\"));
                        if !self.overflow && self.command.first() == Some(&b'G')
                        {
                            emit(Event::Graphics(&self.command[1..]));
                        }
                        self.state = State::Ground;
                    } else {
                        self.state = State::Escape;
                        continue;
                    }
                }
            }
            bytes = rest;
        }
    }
}

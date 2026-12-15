use cryptty::input::kitty::KeyInput;
use cryptty::tmux::agents::Update;
use winit::event::ElementState;
use winit::keyboard::{Key, ModifiersState, NamedKey};

use crate::View;

impl View {
    fn close_picker(&mut self) {
        self.picker = None;
        self.agents.close();
        self.preedit.clear();
        self.refresh_pointer();
        self.window.request_redraw();
    }

    pub(super) fn refresh_picker(&mut self) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        while let Ok(update) = picker.updates.try_recv() {
            match update {
                Update::Jumped => {
                    self.tmux.invalidate();
                    self.close_picker();
                    return;
                }
                Update::JumpFailed(message) => {
                    picker.jumping = false;
                    picker.jump_error = Some(message);
                }
                Update::Error(message) => {
                    picker.jumping = false;
                    picker.error(message);
                }
                Update::List(agents) => picker.update(agents),
            }
            self.window.request_redraw();
        }
    }

    pub(super) fn picker_input(&mut self, input: &KeyInput<'_>) -> bool {
        if self.vim.is_some() || input.state != ElementState::Pressed {
            return self.picker.is_some();
        }
        if !self.preedit.is_empty() {
            if self.picker.is_some()
                && input.key == &Key::Named(NamedKey::Escape)
            {
                self.preedit.clear();
                self.window.request_redraw();
            }
            return self.picker.is_some();
        }
        if self
            .keyboard
            .opens_agent_picker(&input.unmodified, input.modifiers)
        {
            if !input.repeat {
                if self.picker.is_some() {
                    self.close_picker();
                } else {
                    self.interaction.cancel_pointer();
                    self.picker = Some(self.agents.open());
                    self.refresh_pointer();
                    self.window.request_redraw();
                }
            }
            return true;
        }
        let Some(picker) = &mut self.picker else {
            return false;
        };
        picker.jump_error = None;
        let ctrl = match &input.unmodified {
            Key::Character(s) if input.modifiers == ModifiersState::CONTROL => {
                s.as_str()
            }
            _ => "",
        };
        match (input.key, ctrl) {
            (Key::Named(NamedKey::Escape), _) | (_, "g" | "c") => {
                self.close_picker();
            }
            (Key::Named(NamedKey::Enter), _) => {
                if !input.repeat
                    && !picker.jumping
                    && let Some(target) = picker.target().cloned()
                {
                    picker.jumping = true;
                    self.agents.jump(target);
                }
            }
            (Key::Named(NamedKey::ArrowDown), _) | (_, "n") => {
                picker.move_by(1)
            }
            (Key::Named(NamedKey::ArrowUp), _) | (_, "p") => picker.move_by(-1),
            (Key::Named(NamedKey::Backspace), _) | (_, "h") => {
                picker.backspace()
            }
            (_, "u") => picker.clear(),
            _ if (input.modifiers - ModifiersState::SHIFT).is_empty() => {
                if let Some(text) = input.text {
                    picker.type_text(text);
                }
            }
            _ => (),
        }
        self.window.request_redraw();
        true
    }
}

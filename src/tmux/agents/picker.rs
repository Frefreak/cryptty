use std::cmp::Reverse;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};

use super::{Agent, Target, Update};

pub struct Picker {
    pub updates: Receiver<Update>,
    pub jumping: bool,
    pub jump_error: Option<String>,
    opened: Instant,
    matcher: Matcher,
    agents: Vec<Agent>,
    hits: Vec<(u32, usize)>,
    pub(crate) query: String,
    pub(crate) selected: usize,
    pub(crate) message: Option<String>,
}

impl Picker {
    pub(super) fn new(updates: Receiver<Update>) -> Self {
        Self {
            updates,
            jumping: false,
            jump_error: None,
            opened: Instant::now(),
            matcher: Matcher::new(Config::DEFAULT),
            agents: Vec::new(),
            hits: Vec::new(),
            query: String::new(),
            selected: 0,
            message: Some("Looking for agents…".into()),
        }
    }

    pub fn progress(&self) -> f32 {
        let t = (self.opened.elapsed().as_secs_f32() / 0.12).min(1.0);
        1.0 - (1.0 - t).powi(3)
    }

    pub fn update(&mut self, agents: Vec<Agent>) {
        let previous = self.target().cloned();
        self.message = None;
        self.agents = agents;
        self.filter();
        if let Some(target) = previous {
            self.selected = self
                .hits
                .iter()
                .position(|&(_, i)| self.agents[i].target == target)
                .unwrap_or(0);
        }
    }

    pub fn error(&mut self, message: String) {
        self.update(Vec::new());
        self.message = Some(message);
    }

    pub fn target(&self) -> Option<&Target> {
        let (_, i) = *self.hits.get(self.selected)?;
        Some(&self.agents[i].target)
    }

    pub fn move_by(&mut self, delta: isize) {
        let len = self.hits.len();
        if len > 0 {
            let offset = delta.rem_euclid(len as isize) as usize;
            self.selected = (self.selected + offset) % len;
        }
    }

    pub fn type_text(&mut self, text: &str) {
        self.query.extend(text.chars().filter(|c| !c.is_control()));
        self.filter();
    }

    pub fn backspace(&mut self) {
        self.query.pop();
        self.filter();
    }

    pub fn clear(&mut self) {
        self.query.clear();
        self.filter();
    }

    pub(crate) fn rows(&self) -> impl ExactSizeIterator<Item = &Agent> {
        self.hits.iter().map(|&(_, i)| &self.agents[i])
    }

    pub(crate) fn total(&self) -> usize {
        self.agents.len()
    }

    fn filter(&mut self) {
        self.selected = 0;
        self.hits.clear();
        let pattern = Pattern::parse(
            &self.query,
            CaseMatching::Smart,
            Normalization::Smart,
        );
        let mut buf = Vec::new();
        for (index, agent) in self.agents.iter().enumerate() {
            let text = format!(
                "{} {} {} {}",
                agent.program, agent.location, agent.project, agent.title
            );
            let row = Utf32Str::new(&text, &mut buf);
            if let Some(score) = pattern.score(row, &mut self.matcher) {
                self.hits.push((score, index));
            }
        }
        self.hits.sort_by_key(|&(score, _)| Reverse(score));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmux::agents::Status;

    fn row(id: &str, title: &str) -> Agent {
        Agent {
            target: Target::parse("$0", "@1", id).unwrap(),
            location: format!("0:1.{}", &id[1..]),
            project: "even-cloud".into(),
            program: "codex".into(),
            title: title.into(),
            status: Status::Unknown,
        }
    }

    #[test]
    fn movement_wraps_within_filtered_rows() {
        let mut picker = Picker::new(std::sync::mpsc::channel().1);
        let a = row("%1", "日志甲");
        let b = row("%2", "日志乙");
        picker.update(vec![a.clone(), b.clone(), row("%3", "部署")]);
        picker.type_text("日志");
        picker.move_by(-1);
        assert_eq!(picker.target(), Some(&b.target));
        picker.move_by(1);
        assert_eq!(picker.target(), Some(&a.target));
        picker.type_text("甲");
        picker.move_by(-1);
        assert_eq!(picker.target(), Some(&a.target));
        picker.type_text("乙");
        picker.move_by(1);
        assert_eq!(picker.target(), None);
    }

    #[test]
    fn search_resets_selection_and_refresh_tracks_pane() {
        let mut picker = Picker::new(std::sync::mpsc::channel().1);
        let a = row("%1", "查看日志");
        let b = row("%2", "制定部署计划");
        picker.update(vec![a.clone(), b.clone()]);
        picker.move_by(1);
        picker.update(vec![b.clone(), a.clone()]);
        assert_eq!(picker.target(), Some(&b.target));
        picker.type_text("even 部署");
        assert_eq!(picker.rows().len(), 1);
        assert_eq!(picker.target(), Some(&b.target));
        picker.type_text("文");
        assert_eq!(picker.target(), None);
        picker.backspace();
        assert_eq!(picker.target(), Some(&b.target));
        picker.clear();
        picker.type_text("codex 0:1.1");
        assert_eq!(picker.target(), Some(&a.target));
        picker.update(vec![b]);
        assert_eq!(picker.target(), None);
    }
}

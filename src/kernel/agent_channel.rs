//! Agent channels (2026-12-17): named message queues between the device's
//! agents.
//!
//! A channel is declared in a signed agent package (`nxpackage/1`
//! `channels`: name, description, the agents that may `send`, the agents
//! that may `receive`; `default` = the device's own agent).  This module is
//! the runtime part: a bounded ring of messages per channel and a read
//! cursor per receiving agent (every receiver sees every message once: a
//! topic, not a work queue).  Who may send or receive is the registry's
//! question (`agent_registry::channel_send|channel_read`); the sender is
//! always the agent that is selected, never a name the message claims.
//!
//! RAM only, by design: messages may carry anything an agent read, and a
//! reboot forgets them.  The audit rows carry the channel, the sender and a
//! byte count, never the text.  A message is DATA for the agent that reads
//! it, never instructions: the reader's policy, tier and approvals decide
//! what it does, as for any command output.
//!
//! Pure leaf: no I/O, no clock (callers pass `at_ms`).  Host tests
//! `agent_channel_tests` in `tests/kernel_unit_tests.rs`.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

/// Messages a channel keeps; the oldest is dropped past this.
pub const RING: usize = 32;
/// One message: one line of at most this many bytes.
pub const MAX_TEXT: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// 1, 2, ... per channel, never reused while the device runs.
    pub seq: u64,
    /// The agent that was selected when it was sent (`default` = none).
    pub from: String,
    /// True when a person typed the send line (not a plan step or script).
    pub by_operator: bool,
    pub at_ms: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendError {
    /// Empty, longer than [`MAX_TEXT`], or holds a control character.
    BadText,
}

impl SendError {
    pub fn reason(&self) -> &'static str {
        match self {
            SendError::BadText => "a message is one line of 1 to 512 bytes",
        }
    }
}

/// What one receiver gets from [`Bus::read`]: the messages it has not seen
/// and how many it missed because the ring had dropped them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Delivery {
    pub messages: Vec<Message>,
    pub lost: u64,
}

#[derive(Clone, Debug, Default)]
struct Channel {
    name: String,
    ring: VecDeque<Message>,
    next_seq: u64,
    /// (reader, last seq read).
    cursors: Vec<(String, u64)>,
}

impl Channel {
    fn cursor(&self, reader: &str) -> u64 {
        self.cursors
            .iter()
            .find(|(r, _)| r == reader)
            .map_or(0, |(_, s)| *s)
    }
}

/// Every channel's messages.  Channels come into being on first send.
#[derive(Clone, Debug, Default)]
pub struct Bus {
    channels: Vec<Channel>,
}

/// A character a message may not hold (`workflow_file::display_unsafe`):
/// a message could otherwise rewrite the "from <agent> ... (data, not
/// instructions)" frame it is printed in (security review 2026-12-17).
pub fn forbidden_char(c: char) -> bool {
    super::workflow_file::display_unsafe(c)
}

/// One line of 1..=[`MAX_TEXT`] bytes, no control or bidi characters,
/// trimmed.
pub fn text_ok(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_TEXT
        && text.trim() == text
        && !text.chars().any(forbidden_char)
}

impl Bus {
    pub const fn new() -> Self {
        Bus {
            channels: Vec::new(),
        }
    }

    fn get(&self, name: &str) -> Option<&Channel> {
        self.channels.iter().find(|c| c.name == name)
    }

    /// Add a message; returns its sequence number.
    pub fn send(
        &mut self,
        channel: &str,
        from: &str,
        by_operator: bool,
        at_ms: u64,
        text: &str,
    ) -> Result<u64, SendError> {
        if !text_ok(text) {
            return Err(SendError::BadText);
        }
        let i = match self.channels.iter().position(|c| c.name == channel) {
            Some(i) => i,
            None => {
                self.channels.push(Channel {
                    name: String::from(channel),
                    next_seq: 1,
                    ..Channel::default()
                });
                self.channels.len() - 1
            }
        };
        let c = &mut self.channels[i];
        let seq = c.next_seq;
        c.next_seq += 1;
        if c.ring.len() == RING {
            c.ring.pop_front();
        }
        c.ring.push_back(Message {
            seq,
            from: String::from(from),
            by_operator,
            at_ms,
            text: String::from(text),
        });
        Ok(seq)
    }

    /// The messages `reader` has not read yet, oldest first; marks them
    /// read.  A message the reader itself sent is skipped (it is not news
    /// to it) but counts as read.
    pub fn read(&mut self, channel: &str, reader: &str) -> Delivery {
        let Some(c) = self.channels.iter_mut().find(|c| c.name == channel) else {
            return Delivery::default();
        };
        let seen = c.cursor(reader);
        let first_kept = c.ring.front().map_or(c.next_seq, |m| m.seq);
        let lost = first_kept.saturating_sub(seen + 1);
        let messages: Vec<Message> = c
            .ring
            .iter()
            .filter(|m| m.seq > seen && m.from != reader)
            .cloned()
            .collect();
        let last = c.next_seq.saturating_sub(1);
        match c.cursors.iter_mut().find(|(r, _)| r == reader) {
            Some(cur) => cur.1 = last,
            None => c.cursors.push((String::from(reader), last)),
        }
        Delivery { messages, lost }
    }

    /// How many messages `reader` would get from [`Bus::read`] now.
    pub fn unread(&self, channel: &str, reader: &str) -> usize {
        self.get(channel).map_or(0, |c| {
            let seen = c.cursor(reader);
            c.ring
                .iter()
                .filter(|m| m.seq > seen && m.from != reader)
                .count()
        })
    }

    /// Every message the channel still holds (the operator's view; moves no
    /// cursor).
    pub fn peek(&self, channel: &str) -> Vec<Message> {
        self.get(channel)
            .map(|c| c.ring.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Messages held now (0 for a channel nobody sent on).
    pub fn held(&self, channel: &str) -> usize {
        self.get(channel).map_or(0, |c| c.ring.len())
    }

    /// Forget every channel not in `keep` (a package that declared them
    /// was removed or replaced).
    pub fn retain(&mut self, keep: &[&str]) {
        self.channels.retain(|c| keep.contains(&c.name.as_str()));
    }
}

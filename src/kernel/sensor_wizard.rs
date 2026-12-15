//! Sensor connection wizard (2026-11-30, sensor sources): the question and
//! answer flow behind `vitals source wizard`, as a pure state machine.
//!
//! No I/O.  The console glue feeds it the operator's lines and runs the
//! actions it returns - always the same console commands the operator could
//! type (`bus enable`, `vitals source confirm`), so RBAC, origin and audit
//! rules of those commands apply unchanged.  The wizard never connects a
//! sensor by itself: every connection needs a typed `yes` after the sensor
//! has described itself.
//!
//! The wiring text is deliberately generic.  Which header pins carry a UART
//! is board-verify-pending (`hw_bus_policy.rs`) and a product's own pinout
//! is its vendor's; the wizard says so instead of printing pins it cannot
//! stand behind.  The on-device model writes none of this text.
#![allow(dead_code)]

use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Step {
    #[default]
    Idle,
    /// Which sensor port?
    Port,
    /// Which product (when profiles exist)?
    Product,
    /// Wiring read and sensor powered?
    Prepare,
    /// The port is being enabled / scanned (the glue reports back).
    Working,
    /// A sensor was found: connect it?
    Confirm,
    /// Nothing answered: try again?
    Retry,
}

/// A sensor port of this build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortInfo {
    pub name: String,
    /// The operator enabled it (`bus enable`); the QEMU bench port needs none.
    pub enabled: bool,
    /// Needs `bus enable` before it can be used.
    pub needs_enable: bool,
}

/// A sensor product the operator may pick (from `sensor_profile`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductInfo {
    pub label: String,
    pub vendor: String,
    pub model: String,
    pub steps: Vec<String>,
    /// Signed off by the device owner: only then are the steps shown.
    pub reviewed: bool,
    pub signer: String,
    pub date: String,
}

/// What the glue has to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    Say(String),
    /// Ask the operator; the next line is the answer.
    Ask(String),
    /// Run this console command line, then call `ran`.
    Run(String),
    /// Scan this port, then call `scanned`.
    Scan(String),
    /// Finished (done or cancelled): drop the wizard.
    End,
}

#[derive(Default)]
pub struct Wizard {
    pub step: Step,
    pub port: String,
    /// Known products; the glue sets them before `start`.
    pub products: Vec<ProductInfo>,
    /// Index into `products` of the one the operator picked.
    pub product: Option<usize>,
}

fn say(a: &mut Vec<Act>, s: &str) {
    a.push(Act::Say(String::from(s)));
}

fn ask(a: &mut Vec<Act>, s: &str) {
    a.push(Act::Ask(String::from(s)));
}

/// `yes` / `no` / `back` / `cancel` / `retry` words, lenient on case and
/// punctuation.  Anything else is `Other`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    Back,
    Cancel,
    Retry,
    Other,
}

pub fn parse_answer(input: &str) -> Answer {
    let t = input
        .trim()
        .trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let l = t.to_ascii_lowercase();
    match l.as_str() {
        "y" | "yes" | "ok" | "okay" | "ready" | "done" | "go" | "connect" => Answer::Yes,
        "n" | "no" | "nope" => Answer::No,
        "back" | "b" => Answer::Back,
        "cancel" | "quit" | "exit" | "stop" | "q" | "abort" => Answer::Cancel,
        "retry" | "again" | "r" | "scan" => Answer::Retry,
        _ => Answer::Other,
    }
}

impl Wizard {
    /// `const` so `CliState::new` can hold one.
    pub const fn new() -> Wizard {
        Wizard {
            step: Step::Idle,
            port: String::new(),
            products: Vec::new(),
            product: None,
        }
    }

    pub fn active(&self) -> bool {
        self.step != Step::Idle
    }

    pub fn start(&mut self, ports: &[PortInfo]) -> Vec<Act> {
        let mut a = Vec::new();
        self.port.clear();
        self.product = None;
        match ports {
            [] => {
                say(
                    &mut a,
                    "wizard: this build has no sensor port, so a sensor cannot be connected here",
                );
                self.step = Step::Idle;
                a.push(Act::End);
            }
            [only] => {
                say(
                    &mut a,
                    "wizard: connect a sensor to the monitor (type 'cancel' to leave)",
                );
                self.port = only.name.clone();
                self.prepare(ports, &mut a);
            }
            many => {
                say(
                    &mut a,
                    "wizard: connect a sensor to the monitor (type 'cancel' to leave)",
                );
                self.step = Step::Port;
                let names: Vec<&str> = many.iter().map(|p| p.name.as_str()).collect();
                ask(
                    &mut a,
                    &alloc::format!("Which port is the sensor on? {}", names.join(", ")),
                );
            }
        }
        a
    }

    /// After the port: pick the product when there are profiles, else go on.
    fn prepare(&mut self, ports: &[PortInfo], a: &mut Vec<Act>) {
        if self.products.is_empty() {
            self.product = None;
            self.wiring(ports, a);
            return;
        }
        self.step = Step::Product;
        say(a, "wizard: which sensor product is it?");
        for (i, p) in self.products.iter().enumerate() {
            say(a, &alloc::format!("  {}) {}", i + 1, p.label));
        }
        say(a, "  0) another product, or I am not sure");
        ask(a, "Type the number of the product.");
    }

    fn wiring(&mut self, ports: &[PortInfo], a: &mut Vec<Act>) {
        self.step = Step::Prepare;
        let info = ports.iter().find(|p| p.name == self.port);
        say(a, &alloc::format!("wizard: sensor port {}", self.port));
        if let Some(p) = self.product.and_then(|i| self.products.get(i)) {
            if p.reviewed {
                say(
                    a,
                    &alloc::format!(
                        "wizard: wiring for {} (reviewed by {}, {}):",
                        p.label,
                        p.signer,
                        p.date
                    ),
                );
                for (n, s) in p.steps.iter().enumerate() {
                    say(a, &alloc::format!("  {}. {}", n + 1, s));
                }
            } else {
                say(a, &alloc::format!("wizard: a profile for {} exists but has not been reviewed, so its wiring is not shown here - use the product's own manual.", p.label));
            }
        }
        if info.is_some_and(|p| p.needs_enable) {
            say(a, "wizard: 3.3 V logic only (never 5 V). Connect the sensor's TX to the board's RX, the sensor's RX to the board's TX, and the grounds together.");
            say(a, "wizard: the header pin numbers and the sensor's own pinout are not known to this wizard - use the board manual and the sensor's manual.");
            say(a, "wizard: the port runs at 19200 baud, 8 data bits, no parity, 1 stop bit; the sensor must be set to the same.");
        } else {
            say(a, "wizard: this port needs no wiring (it is a test link).");
        }
        say(a, "wizard: a sensor that touches a patient needs an isolated, approved front end - this software cannot make it safe.");
        ask(
            a,
            "Is the sensor wired and powered on? (yes / back / cancel)",
        );
    }

    /// The operator's line.
    pub fn reply(&mut self, input: &str, ports: &[PortInfo]) -> Vec<Act> {
        let mut a = Vec::new();
        let ans = parse_answer(input);
        if ans == Answer::Cancel {
            say(&mut a, "wizard: cancelled, nothing was connected");
            a.push(Act::Run(String::from("vitals source cancel")));
            self.step = Step::Idle;
            a.push(Act::End);
            return a;
        }
        match self.step {
            Step::Idle | Step::Working => {}
            Step::Port => {
                let t = input.trim().to_ascii_lowercase();
                let pick = ports.iter().find(|p| p.name == t).or_else(|| {
                    t.parse::<usize>()
                        .ok()
                        .and_then(|n| n.checked_sub(1))
                        .and_then(|i| ports.get(i))
                });
                match pick {
                    Some(p) => {
                        self.port = p.name.clone();
                        self.prepare(ports, &mut a);
                    }
                    None => {
                        let names: Vec<&str> = ports.iter().map(|p| p.name.as_str()).collect();
                        ask(
                            &mut a,
                            &alloc::format!("Please type one of: {}", names.join(", ")),
                        );
                    }
                }
            }
            Step::Product => {
                let t = input.trim();
                let pick = t
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n <= self.products.len());
                match (pick, ans) {
                    (Some(0), _) => {
                        self.product = None;
                        self.wiring(ports, &mut a);
                    }
                    (Some(n), _) => {
                        self.product = Some(n - 1);
                        self.wiring(ports, &mut a);
                    }
                    (None, Answer::Back) if ports.len() > 1 => {
                        self.step = Step::Port;
                        let names: Vec<&str> = ports.iter().map(|p| p.name.as_str()).collect();
                        ask(
                            &mut a,
                            &alloc::format!("Which port is the sensor on? {}", names.join(", ")),
                        );
                    }
                    _ => ask(
                        &mut a,
                        &alloc::format!("Please type a number from 0 to {}.", self.products.len()),
                    ),
                }
            }
            Step::Prepare => match ans {
                Answer::Yes => self.go(ports, &mut a),
                Answer::Back if !self.products.is_empty() => self.prepare(ports, &mut a),
                Answer::Back if ports.len() > 1 => {
                    self.step = Step::Port;
                    let names: Vec<&str> = ports.iter().map(|p| p.name.as_str()).collect();
                    ask(
                        &mut a,
                        &alloc::format!("Which port is the sensor on? {}", names.join(", ")),
                    );
                }
                _ => ask(
                    &mut a,
                    "Is the sensor wired and powered on? (yes / back / cancel)",
                ),
            },
            Step::Confirm => match ans {
                Answer::Yes => {
                    self.step = Step::Working;
                    a.push(Act::Run(String::from("vitals source confirm")));
                }
                Answer::No | Answer::Back => {
                    say(&mut a, "wizard: not connected");
                    a.push(Act::Run(String::from("vitals source cancel")));
                    self.step = Step::Idle;
                    a.push(Act::End);
                }
                _ => ask(
                    &mut a,
                    "Connect this sensor and show its readings as UNVERIFIED SOURCE? (yes / no)",
                ),
            },
            Step::Retry => match ans {
                Answer::Yes | Answer::Retry => self.go(ports, &mut a),
                Answer::No | Answer::Back => {
                    say(&mut a, "wizard: stopped, nothing was connected");
                    self.step = Step::Idle;
                    a.push(Act::End);
                }
                _ => ask(&mut a, "Scan again? (retry / cancel)"),
            },
        }
        a
    }

    /// Enable the port if it needs it, then scan.
    fn go(&mut self, ports: &[PortInfo], a: &mut Vec<Act>) {
        self.step = Step::Working;
        let info = ports.iter().find(|p| p.name == self.port);
        if info.is_some_and(|p| p.needs_enable && !p.enabled) {
            say(
                a,
                &alloc::format!("wizard: enabling {} (19200 baud)", self.port),
            );
            a.push(Act::Run(alloc::format!("bus enable {}", self.port)));
        } else {
            a.push(Act::Scan(self.port.clone()));
        }
    }

    /// The glue ran a command; `ok` = the port is now usable (for `bus
    /// enable`) or the command succeeded (for `vitals source confirm`).
    pub fn ran(&mut self, command: &str, ok: bool, ports: &[PortInfo]) -> Vec<Act> {
        let mut a = Vec::new();
        if command.starts_with("bus enable") {
            if ok {
                a.push(Act::Scan(self.port.clone()));
            } else {
                say(
                    &mut a,
                    "wizard: the port could not be enabled (see the message above)",
                );
                self.step = Step::Retry;
                ask(&mut a, "Fix that and scan again? (retry / cancel)");
            }
        } else if command == "vitals source confirm" {
            self.step = Step::Idle;
            if ok {
                say(&mut a, "wizard: connected. Open a monitor screen to see it, for example 'monitor icu_bedside'; the footer says UNVERIFIED SOURCE and these readings never raise an alarm.");
                say(&mut a, "wizard: the sensor is saved and reconnects after a reboot when the same sensor answers.");
            } else {
                say(
                    &mut a,
                    "wizard: could not connect the sensor (see the message above)",
                );
            }
            a.push(Act::End);
        }
        let _ = ports;
        a
    }

    /// The glue scanned the port and a sensor described itself as
    /// `vendor` / `model`.  If the operator named a product and this is
    /// another, say so before asking: the wiring they just followed was for
    /// something else.
    pub fn found(&mut self, vendor: &str, model: &str) -> Vec<Act> {
        let mut a = Vec::new();
        if let Some(p) = self.product.and_then(|i| self.products.get(i)) {
            if p.vendor != vendor || p.model != model {
                say(&mut a, &alloc::format!("wizard: you chose {}, but the sensor says it is {} {}. The wiring shown was not for it.", p.label, vendor, model));
            }
        }
        a.extend(self.scanned(true));
        a
    }

    /// The glue scanned the port.
    pub fn scanned(&mut self, found: bool) -> Vec<Act> {
        let mut a = Vec::new();
        if found {
            self.step = Step::Confirm;
            ask(
                &mut a,
                "Connect this sensor and show its readings as UNVERIFIED SOURCE? (yes / no)",
            );
        } else {
            self.step = Step::Retry;
            say(&mut a, "wizard: nothing answered. Check TX and RX are not swapped, the sensor is powered, 3.3 V, 19200 baud 8N1.");
            ask(&mut a, "Scan again? (retry / cancel)");
        }
        a
    }
}

use nxmdm::bluetooth::{Change, Code, InReport, Level, No, Policy, Sensor, Stored};
use nxmdm::idle::{clearly_idle, InUse};
use nxmdm::lock::{typed, Typed};
use nxmdm::report::{self, Facts, InstalledApp};
use nxmdm::state::Device;
use nxmdm::{profile, time, Action, Lock, Next, Refusal, State, Status};

const NOW: u64 = 29_830_000;

fn body(seq: u64, lines: &str) -> profile::Profile {
    let end = time::format_minutes(NOW + 60);
    profile::parse(&format!(
        "nxmdm 2\ndevice bed2\nseq {seq}\nexpires {end}\n{lines}end\n"
    ))
    .unwrap()
}

const BED2: Device = Device {
    id: "bed2",
    now: Some(NOW),
    keeps_state: true,
    has_bluetooth: true,
};

/// Through the file each time, as on the device.
fn saved(s: &State) -> State {
    let back = State::parse(&s.serialize()).expect("reads its own file");
    assert_eq!(&back, s);
    back
}

fn status(s: &State) -> Vec<Status> {
    s.commands.iter().map(|e| e.status).collect()
}

#[test]
fn fixtures_are_judged_as_listed() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/mdm");
    let list = std::fs::read_to_string(format!("{dir}/expect.txt")).unwrap();
    let mut seen = 0;
    for line in list
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let (file, want) = line.split_once(' ').unwrap();
        let text = std::fs::read_to_string(format!("{dir}/{file}.conf")).unwrap();
        let got = profile::parse(&text).map_or_else(|r| r.code(), |_| "ok");
        assert_eq!(got, want.trim(), "{file}");
        seen += 1;
    }
    let files = std::fs::read_dir(dir).unwrap().filter(|e| {
        e.as_ref()
            .unwrap()
            .path()
            .extension()
            .is_some_and(|x| x == "conf")
    });
    assert_eq!(seen, files.count(), "a fixture is not in expect.txt");
}

#[test]
fn time_has_one_spelling_and_real_days() {
    assert_eq!(time::parse_minutes("1970-01-01T00:00Z"), Some(0));
    assert_eq!(
        time::parse_minutes("2000-03-01T00:01Z"),
        Some(951_868_800 / 60 + 1)
    );
    assert_eq!(
        time::parse_minutes("2028-02-29T12:00Z")
            .map(time::format_minutes)
            .as_deref(),
        Some("2028-02-29T12:00Z")
    );
    for day in 0..60_000 {
        assert_eq!(
            time::parse_minutes(&time::format_minutes(day * 1440 + 7)),
            Some(day * 1440 + 7)
        );
    }
    for bad in [
        "2027-02-29T00:00Z",
        "2027-13-01T00:00Z",
        "2027-01-01T24:00Z",
        "2027-01-01 00:00Z",
        "2027-1-01T00:00Z",
        "2027-01-01T00:00",
        "1969-12-31T23:59Z",
        "",
    ] {
        assert_eq!(time::parse_minutes(bad), None, "{bad}");
    }
}

#[test]
fn who_may_apply_what_and_when() {
    let none = State::default();
    let p = body(5, "command 1 reboot\n");
    assert_eq!(none.judge(&p, &BED2), Ok(true));
    assert_eq!(
        none.judge(&p, &Device { id: "bed3", ..BED2 }),
        Err(Refusal::OtherDevice)
    );
    assert_eq!(
        none.judge(&p, &Device { now: None, ..BED2 }),
        Err(Refusal::NoClock)
    );
    assert_eq!(
        none.judge(
            &p,
            &Device {
                now: Some(NOW + 60),
                ..BED2
            }
        ),
        Err(Refusal::Expired)
    );
    assert_eq!(
        none.judge(
            &p,
            &Device {
                keeps_state: false,
                now: None,
                ..BED2
            }
        ),
        Err(Refusal::Forgets)
    );
    let settings_only = body(5, "startup off\n");
    assert_eq!(
        none.judge(
            &settings_only,
            &Device {
                keeps_state: false,
                ..BED2
            }
        ),
        Ok(true)
    );
    let applied = none.apply(&p);
    assert_eq!(
        applied.judge(&p, &Device { now: None, ..BED2 }),
        Ok(false),
        "the applied one again"
    );
    assert_eq!(applied.judge(&body(4, ""), &BED2), Err(Refusal::Rollback));
}

#[test]
fn a_command_runs_once_in_order_through_a_power_cut_at_every_step() {
    let mut s = State::default().apply(&body(
        5,
        "command 1 run-app a\ncommand 2 reboot\ncommand 3 run-app b\n",
    ));
    // Not into an open dialogue or app.
    assert_eq!(s.step(Some(NOW), false, false), Next::Nothing);
    let Next::Start(c) = s.step(Some(NOW), true, false) else {
        panic!("app starts on a device in use")
    };
    assert_eq!((c.id, c.action), (1, Action::RunApp("a".into())));
    // Cut after "started" was saved: never repeated.
    let mut cut = saved(&s);
    assert!(cut.after_boot());
    assert_eq!(status(&cut)[0], Status::Unknown);
    assert!(!cut.after_boot());
    // The normal way: nothing else begins while one runs.
    assert_eq!(s.step(Some(NOW), true, true), Next::Nothing);
    s.finish(1, Status::Done);
    // The restart waits for a person and holds back the app after it.
    assert_eq!(s.step(Some(NOW), true, false), Next::Changed);
    let mut s = saved(&s);
    assert_eq!(s.step(Some(NOW), true, false), Next::Nothing);
    assert_eq!(
        status(&s),
        [Status::Done, Status::NeedsPerson, Status::Waiting]
    );
    assert_eq!(s.person_agrees(None), None, "no clock");
    assert_eq!(s.person_agrees(Some(NOW + 60)), None, "ran out");
    assert_eq!(s.person_agrees(Some(NOW)).map(|c| c.id), Some(2));
    // A key in the notice stops it; when idle it goes by itself.
    s.finish(2, Status::NeedsPerson);
    assert!(matches!(s.step(Some(NOW), true, true), Next::Start(c) if c.action == Action::Reboot));
    let mut s = saved(&s);
    assert!(s.after_boot());
    assert_eq!(status(&s)[1], Status::Done);
    assert_eq!(
        s.step(None, true, true),
        Next::Nothing,
        "no clock after the restart: wait, do not judge"
    );
    assert_eq!(s.step(Some(NOW + 60), true, true), Next::Changed);
    assert_eq!(status(&s)[2], Status::Expired);
    assert_eq!(s.step(Some(NOW + 60), true, true), Next::Nothing);
}

#[test]
fn a_newer_profile_gives_up_what_waits_and_never_repeats_an_id() {
    let mut s = State::default().apply(&body(5, "command 1 run-app a\ncommand 2 reboot\n"));
    let _ = s.step(Some(NOW), true, false);
    s.finish(1, Status::Done);
    let mut s = s.apply(&body(
        6,
        "command 1 run-app a\ncommand 2 reboot\ncommand 3 run-app b\n",
    ));
    assert_eq!(status(&s), [Status::Done, Status::Expired, Status::Waiting]);
    assert!(matches!(s.step(Some(NOW), true, true), Next::Start(c) if c.id == 3));
    // Without commands the floor stays.
    let s = s.apply(&body(7, ""));
    assert_eq!((s.seq, s.last_cmd), (7, 3));
    // However many profiles pass unseen, the file stays readable.
    let many: String = (0..8)
        .map(|i| format!("command {} run-app a\n", 100 + i))
        .collect();
    let mut s = s.apply(&body(8, &many));
    for seq in 9..20u32 {
        let more: String = (0..8)
            .map(|i| format!("command {} reboot\n", seq * 100 + i))
            .collect();
        s = saved(&s.apply(&body(u64::from(seq), &more)));
    }
}

#[test]
fn state_files_old_damaged_and_whole() {
    let old = State::parse("seq 7\ncmd 13\nend\n").unwrap();
    assert_eq!((old.seq, old.last_cmd, old.commands.len()), (7, 13, 0));
    let hash = "ab".repeat(32);
    let s = State::default().apply(&body(
        5,
        &format!("require app a sha256 {hash}\nrequire app b\ncommand 1 reboot\n"),
    ));
    let text = s.serialize();
    saved(&s);
    for cut in 0..text.len() - 1 {
        assert_eq!(State::parse(&text[..cut]), None, "cut at {cut}");
    }
    for bad in [
        "",
        "seq 7\ncmd 13\ncommand 1 done reboot\nend\n",
        "nxmdm-state 2\nseq 1\ncmd 1\nend\nend\n",
        "nxmdm-state 2\nseq 1\ncmd 1\ncommand 1 perhaps reboot\nend\n",
    ] {
        assert_eq!(State::parse(bad), None, "{bad:?}");
    }
}

#[test]
fn every_unknown_or_true_fact_keeps_the_device_on() {
    let quiet = InUse {
        foreground: Some(false),
        input: Some(false),
        screen: Some(false),
        recording: Some(false),
        usb_share: Some(false),
        medical_client: Some(false),
        sensor: Some(false),
        records: Some(false),
        update: Some(false),
        model: Some(false),
        group_output: Some(false),
    };
    assert_eq!(clearly_idle(&quiet), Ok(()));
    assert!(clearly_idle(&InUse::default()).is_err());
    let set: [(&str, fn(&mut InUse) -> &mut Option<bool>); 11] = [
        ("app-open", |f| &mut f.foreground),
        ("recent-input", |f| &mut f.input),
        ("screen-in-use", |f| &mut f.screen),
        ("recording", |f| &mut f.recording),
        ("usb-share", |f| &mut f.usb_share),
        ("medical-client", |f| &mut f.medical_client),
        ("sensor", |f| &mut f.sensor),
        ("records", |f| &mut f.records),
        ("update", |f| &mut f.update),
        ("model", |f| &mut f.model),
        ("group-output", |f| &mut f.group_output),
    ];
    for (reason, field) in set {
        for value in [None, Some(true)] {
            let mut f = quiet;
            *field(&mut f) = value;
            assert_eq!(clearly_idle(&f), Err(reason));
        }
    }
}

#[test]
fn the_report_tells_missing_from_different() {
    let s = State::default().apply(&body(
        5,
        &format!(
            "require app a sha256 {}\nrequire app b\nrequire app c\ncommand 1 reboot\n",
            "ab".repeat(32)
        ),
    ));
    let app = |name: &str, sha| InstalledApp {
        name: name.into(),
        wasm: false,
        sha256: sha,
    };
    let facts = |apps| Facts {
        device: "bed2",
        os: "1",
        refused: None,
        startup: None,
        apps,
        bluetooth: None,
    };
    let apps = [app("a", Some([1; 32])), app("b", None)];
    let out = report::text(&s, &facts(&apps));
    for line in [
        "\ncommand 1 waiting reboot\n",
        "\ndifferent a\n",
        "\nmissing c\n",
        "\ncompliant no\nend\n",
        "\napp b python unreadable\n",
    ] {
        assert!(out.contains(line), "{line:?} in {out}");
    }
    let apps = [app("a", Some([0xab; 32])), app("b", None), app("c", None)];
    assert!(report::text(&s, &facts(&apps)).ends_with("\ncompliant yes\nend\n"));
}

#[test]
fn a_lock_stays_until_a_newer_profile_or_an_admin_lifts_it() {
    let locked =
        State::default().apply(&body(5, "lock on\ncommand 1 run-app a\ncommand 2 reboot\n"));
    let mut s = saved(&locked);
    assert_eq!(s.lock, Lock::On);
    // The app is not run and does not hold the restart back, prompt or not.
    assert!(matches!(s.step(Some(NOW), false, false), Next::Locked(c) if c.id == 1));
    assert_eq!(status(&saved(&s)), [Status::FailedLocked, Status::Waiting]);
    assert!(matches!(s.step(Some(NOW), true, true), Next::Start(c) if c.id == 2));
    // No lock line: unchanged.  Lifted here: the same profile stays without.
    let mut s = s.apply(&body(6, "startup off\n"));
    assert_eq!(s.lock, Lock::On);
    assert!(s.unlock_here() && !s.unlock_here());
    let s = saved(&s);
    assert_eq!(s.lock, Lock::OffLocal);
    assert_eq!(s.judge(&body(6, "lock on\n"), &BED2), Ok(false));
    assert_eq!(s.apply(&body(7, "")).lock, Lock::OffLocal);
    assert_eq!(s.apply(&body(7, "lock on\n")).lock, Lock::On);
    assert_eq!(locked.apply(&body(7, "lock off\n")).lock, Lock::Off);
    let forgets = Device {
        keeps_state: false,
        ..BED2
    };
    for line in ["lock on\n", "lock off\n"] {
        assert_eq!(
            State::default().judge(&body(5, line), &forgets),
            Err(Refusal::Forgets)
        );
    }
    let report = |s: &State| {
        report::text(
            s,
            &Facts {
                device: "bed2",
                os: "1",
                refused: None,
                startup: None,
                apps: &[],
                bluetooth: None,
            },
        )
    };
    assert!(report(&locked).contains("\nlock on\n"));
    assert!(report(&s).contains("\nlock off local\n"));
}

#[test]
fn starting_over_takes_nothing_old() {
    let s = saved(&State::start_over(7, 13));
    assert_eq!(s.lock, Lock::Off);
    assert_eq!(s.judge(&body(7, "lock on\n"), &BED2), Ok(false));
    assert_eq!(s.judge(&body(6, ""), &BED2), Err(Refusal::Rollback));
    let s = s.apply(&body(8, "command 13 reboot\ncommand 14 reboot\n"));
    assert_eq!(
        s.commands.iter().map(|e| e.command.id).collect::<Vec<_>>(),
        [14]
    );
}

#[test]
fn a_locked_console_takes_five_things() {
    for (line, want) in [
        ("help", Typed::Help),
        (" mdm ", Typed::Status),
        ("mdm  status", Typed::Status),
        ("mdm reboot", Typed::Reboot),
        ("startup run", Typed::StartApp),
        ("mdm unlock", Typed::Unlock),
        ("mdm unlock --by a b|c 123456", Typed::Unlock),
    ] {
        assert_eq!(typed(line), want, "{line}");
    }
    for line in [
        "",
        "yes",
        "ls",
        "reboot",
        "app run a",
        "startup",
        "startup run a",
        "startup set a",
        "startup off",
        "help me",
        "MDM status",
        "mdm status | grep x",
        "mdm status; ls",
        "mdm reboot now",
        "mdm apply",
        "mdm report",
        "mdm reset 1 1",
        "mdm unlok --by a b 1",
        "fault as-agent mdm status",
        "python",
        "what is mdm",
    ] {
        assert_eq!(typed(line), Typed::Refused, "{line}");
    }
}

#[test]
fn the_service_reads_what_the_device_writes_and_nothing_else() {
    let mut s = State::default().apply(&body(
        5,
        "lock on\nrequire app gone\nrequire app ward\ncommand 1 run-app ward\ncommand 2 reboot\n",
    ));
    s.finish(1, Status::FailedLocked);
    let apps = [
        InstalledApp {
            name: "ward".into(),
            wasm: false,
            sha256: None,
        },
        InstalledApp {
            name: "calc".into(),
            wasm: true,
            sha256: Some([7; 32]),
        },
    ];
    let text = report::text(
        &s,
        &Facts {
            device: "bed2",
            os: "0.9.1",
            refused: Some(Refusal::NoClock),
            startup: Some("ward keep"),
            apps: &apps,
            bluetooth: None,
        },
    );
    let r = report::parse(&text).unwrap_or_else(|| panic!("not read: {text}"));
    assert_eq!(
        (r.device.as_str(), r.os.as_str(), r.seq),
        ("bed2", "0.9.1", 5)
    );
    assert_eq!((r.expires, r.last_cmd), (s.expires, s.last_cmd));
    assert_eq!((r.refused, r.lock), (Some(Refusal::NoClock), Lock::On));
    assert_eq!(r.startup, Some(("ward".into(), true)));
    assert_eq!(r.commands, s.commands);
    assert_eq!(r.apps, apps);
    assert_eq!(r.missing, ["gone"]);
    assert!(r.different.is_empty() && !r.compliant);

    let none = text.replace("startup ward keep", "startup none");
    assert_eq!(report::parse(&none).unwrap().startup, None);
    for bad in [
        text.replace("lock on\n", ""),
        text.replace("lock on\n", "lock on\nlock on\n"),
        text.replace("lock on\n", "lock on\npatient x\n"),
        text.replace("report 2", "report 1"),
        text.replace("device bed2", "device <b>"),
        text.replace("os 0.9.1", "os <script>"),
        text.replace("\nend\n", "\n"),
        text.clone() + "\n",
    ] {
        assert_eq!(report::parse(&bad), None, "{bad}");
    }
}

#[test]
fn a_parcel_is_exactly_its_two_parts() {
    use nxmdm::sync::{pack, unpack, MAX_PARCEL, MAX_SIGNATURE};
    let body = pack(b"profile", b"sig").unwrap();
    assert_eq!(unpack(&body), Some((&b"profile"[..], &b"sig"[..])));
    for n in 0..body.len() {
        assert_eq!(unpack(&body[..n]), None);
    }
    assert_eq!(unpack(&[&body[..], b"x"].concat()), None);
    let mut huge = body;
    huge[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(unpack(&huge), None);
    assert!(pack(b"", b"s").is_none() && pack(b"p", b"").is_none());
    let full = pack(&[1; profile::MAX_BYTES], &[2; MAX_SIGNATURE]).unwrap();
    assert_eq!(full.len(), MAX_PARCEL);
    assert!(pack(&[1; profile::MAX_BYTES + 1], b"s").is_none());
}

#[test]
fn check_ins_are_spread_and_an_open_app_is_left_alone() {
    use nxmdm::sync::{Timetable, BACKOFF_CAP_S, PERIOD_APP_S, PERIOD_PROMPT_S};
    let mut t = Timetable::new();
    assert!(t.is_due(0, true, false), "the first one after the start");
    for (random, fifths) in [(0, 4), (500, 5), (999, 6)] {
        t.on_success(1000, random);
        for (open, period) in [(false, PERIOD_PROMPT_S), (true, PERIOD_APP_S)] {
            let at = t.next_at(open, false).unwrap() - 1000;
            assert!(at.abs_diff(period * fifths / 5) <= period / 500, "{at}");
        }
    }
    // A changed report goes out soon, but not over an open app.
    assert!(t.is_due(1030, false, true) && !t.is_due(1029, false, true));
    assert!(!t.is_due(1030, true, true));
    // Failures double up to the cap and hold back a changed report too.
    let mut waits = Vec::new();
    for _ in 0..12 {
        t.on_failure(2000);
        waits.push(t.next_at(false, true).unwrap() - 2000);
    }
    assert_eq!(waits[..3], [60, 120, 240]);
    assert_eq!(waits[11], BACKOFF_CAP_S);
    t.on_success(9000, 0);
    t.on_cancel(9000);
    t.on_cancel(9000);
    assert_eq!(t.next_at(false, false), Some(9060));
}

const ON_LIST: Sensor = Sensor {
    random: false,
    address: [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff],
};

fn policy(level: Level) -> Policy {
    Policy {
        on: true,
        level,
        sensors: vec![ON_LIST],
    }
}

#[test]
fn who_may_pair_connect_and_use_at_each_level() {
    use {Code::*, Level::*, No::*};
    // The same digits as a random address are another device.
    let other = Sensor {
        random: true,
        ..ON_LIST
    };
    // Listed: staff / Admin, unlisted: staff / Admin.
    for (level, ls, la, us, ua) in [
        (
            High,
            Ok(Required),
            Ok(Required),
            Err(NotListed),
            Err(NotListed),
        ),
        (
            Standard,
            Ok(Required),
            Ok(Optional),
            Err(NeedsAdmin),
            Ok(Optional),
        ),
        (
            Basic,
            Ok(Optional),
            Ok(Optional),
            Err(NeedsAdmin),
            Ok(Optional),
        ),
    ] {
        let p = policy(level);
        assert_eq!(p.may_pair(ON_LIST, false), ls);
        assert_eq!(p.may_pair(ON_LIST, true), la);
        assert_eq!(p.may_pair(other, false), us);
        assert_eq!(p.may_pair(other, true), ua);
        assert_eq!(p.may_connect(ON_LIST), Ok(()));
    }
    let high = policy(High);
    assert_eq!(high.may_connect(other), Err(NotListed));
    assert_eq!(high.may_use(true, false), Err(NeedsCode));
    assert_eq!(high.may_use(false, true), Err(NeedsCode));
    assert_eq!(high.may_use(true, true), Ok(()));
    assert_eq!(high.may_switch_on(), Err(AdminOffOnly));
    for level in [Standard, Basic] {
        let p = policy(level);
        assert_eq!(p.may_connect(other), Ok(()));
        assert_eq!(p.may_use(false, false), Ok(()));
        assert_eq!(p.may_switch_on(), Ok(()));
    }
    assert!(Basic < Standard && Standard < High);
}

#[test]
fn a_bluetooth_block_needs_a_device_that_has_it_and_remembers() {
    let p = body(
        5,
        "bluetooth allow aa:bb:cc:dd:ee:ff\nbluetooth level high\nbluetooth on\n",
    );
    assert_eq!(p.bluetooth, Some(Change::Set(policy(Level::High))));
    assert_eq!(body(5, "").bluetooth, None);
    let Some(Change::Set(plain)) = body(5, "bluetooth on\n").bluetooth else {
        panic!("no policy");
    };
    assert_eq!(plain.level, Level::Standard);
    let judge = |keeps_state, has_bluetooth| {
        State::default().judge(
            &p,
            &Device {
                keeps_state,
                has_bluetooth,
                ..BED2
            },
        )
    };
    assert_eq!(judge(true, true), Ok(true));
    assert_eq!(judge(false, true), Err(Refusal::Forgets));
    assert_eq!(judge(true, false), Err(Refusal::NoBluetooth));
    assert_eq!(judge(false, false), Err(Refusal::NoBluetooth));
    assert_eq!(Refusal::NoBluetooth.code(), "MD14");
    let applied = State::default().apply(&p);
    assert_eq!(applied.judge(&p, &BED2), Ok(false));
    // An older image has to be able to read this file.
    assert!(!applied.serialize().contains("bluetooth"));
}

#[test]
fn a_policy_file_is_whole_or_nothing() {
    for level in [Level::Basic, Level::Standard, Level::High] {
        for n in [0u8, 8] {
            let policy = Policy {
                on: n == 0,
                level,
                sensors: (0..n)
                    .map(|i| Sensor {
                        random: i % 2 == 1,
                        address: [0xc0, 0, 0, 0, 0, i],
                    })
                    .collect(),
            };
            let stored = Stored { seq: 6, policy };
            let text = stored.serialize();
            assert_eq!(Stored::parse(&text), Some(stored), "{text}");
            for cut in 0..text.len() {
                assert_eq!(Stored::parse(&text[..cut]), None, "{cut} of {text}");
            }
            for more in ["\n", "end\n", "bluetooth on\n"] {
                assert_eq!(Stored::parse(&format!("{text}{more}")), None);
            }
        }
    }
    let unmanaged = "nxbt-policy 1\nseq 6\nbluetooth unmanaged\nend\n";
    assert_eq!(Stored::parse(unmanaged), None);
}

#[test]
fn a_report_without_a_policy_is_as_before() {
    let text = |bluetooth| {
        report::text(
            &State::default(),
            &Facts {
                device: "bed2",
                os: "1",
                refused: None,
                startup: None,
                apps: &[],
                bluetooth,
            },
        )
    };
    assert!(!text(None).contains("bluetooth"));
    assert_eq!(report::parse(&text(None)).unwrap().bluetooth, None);
    let on = InReport::InForce {
        on: true,
        level: Level::High,
        listed: 2,
    };
    for (fact, line, compliant) in [
        (on, "\nbluetooth on high listed 2\n", "yes"),
        (InReport::Damaged, "\nbluetooth damaged\n", "no"),
    ] {
        let out = text(Some(fact));
        assert!(out.contains(line), "{out}");
        assert!(out.ends_with(&format!("\ncompliant {compliant}\nend\n")));
        assert_eq!(report::parse(&out).unwrap().bluetooth, Some(fact));
        let twice = out.replace(line, &format!("{line}{}", &line[1..]));
        assert_eq!(report::parse(&twice), None);
    }
    let many = text(Some(on)).replace("listed 2", "listed 9");
    assert_eq!(report::parse(&many), None);
}

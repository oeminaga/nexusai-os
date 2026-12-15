//! Host tests for `kernel/answer_policy.rs` (2026-12-01).  Mounts the REAL
//! leaf via `#[path]`.

extern crate alloc;

#[path = "../src/kernel/answer_policy.rs"]
mod answer_policy;

use answer_policy::*;

fn lex(words: &[&str]) -> Lexicon {
    Lexicon::build(
        words
            .iter()
            .enumerate()
            .map(|(i, w)| (i as u32, w.as_bytes())),
    )
}

// Ranked like a BPE vocabulary: common words first.
const WORDS: &[&str] = &[
    "the", "what", "is", "that", "chat", "heat", "cancer", "state", "prostate", "lung", "test",
    "make", "treat", "blood", "pressure", "dancer", "hello", "network", "status",
];

#[test]
fn board_case_porsatte_and_ehat() {
    let l = lex(WORDS);
    let p = Policy::DEFAULT;
    let q = b"ehat is porsatte cancer?";
    let fixes = check_prompt(q, &l, &p);
    assert_eq!(apply(q, &fixes), "what is prostate cancer?");
}

#[test]
fn known_words_and_inflections_untouched() {
    let l = lex(WORDS);
    let p = Policy::DEFAULT;
    for q in [
        &b"what is cancer"[..],
        b"cancers treated testing making",
        b"the DICOM network",
    ] {
        assert!(
            check_prompt(q, &l, &p).is_empty(),
            "{}",
            String::from_utf8_lossy(q)
        );
    }
}

#[test]
fn commands_paths_numbers_not_checked() {
    let l = lex(WORDS);
    let p = Policy::DEFAULT;
    assert!(check_prompt(b"llm status /var/log ab12cd net_gmac", &l, &p).is_empty());
}

#[test]
fn unknown_with_nothing_close_is_left_alone() {
    let l = lex(WORDS);
    assert!(check_prompt(b"what is xylophonics", &l, &Policy::DEFAULT).is_empty());
}

#[test]
fn rank_limit_hides_rare_suggestions() {
    let l = lex(WORDS);
    let mut p = Policy::DEFAULT;
    p.spell_rank_limit = 5; // "prostate" is rank 8
    let q = b"porsatte";
    assert!(check_prompt(q, &l, &p).is_empty());
}

#[test]
fn spell_check_off() {
    let mut p = Policy::DEFAULT;
    p.spell_check = false;
    assert!(check_prompt(b"ehat", &lex(WORDS), &p).is_empty());
}

#[test]
fn typo_distance_cases() {
    // Half edits: neighbour key + first letter = 2; swap = 1.
    assert_eq!(typo_distance(b"ehat", b"what", 4), 2);
    assert_eq!(typo_distance(b"ehat", b"that", 4), 3);
    assert_eq!(typo_distance(b"porsatte", b"prostate", 4), 2);
    assert!(typo_distance(b"porsatte", b"forstate", 4) > 2);
    assert_eq!(typo_distance(b"abc", b"abc", 2), 0);
    assert_eq!(typo_distance(b"abcdef", b"a", 2), 3);
}

#[test]
fn policy_parse_and_bad_values_keep_defaults() {
    let p = Policy::parse(include_str!("../assets/answer_policy.conf"));
    assert_eq!(p, Policy::DEFAULT, "asset and DEFAULT must agree");
    let q = Policy::parse("spell_check = maybe\nconf_min_mean_milli = x\nconfidence_check = off\n");
    assert!(q.spell_check);
    assert_eq!(q.conf_min_mean_milli, Policy::DEFAULT.conf_min_mean_milli);
    assert!(!q.confidence_check);
}

#[test]
fn confidence_verdicts() {
    let p = Policy::DEFAULT;
    let mut s = ConfidenceStats::default();
    for _ in 0..4 {
        s.record(900, &p);
    }
    assert_eq!(verdict(&s, &p), Verdict::NoVerdict);
    for _ in 0..10 {
        s.record(900, &p);
    }
    assert_eq!(verdict(&s, &p), Verdict::Confident);
    let mut low = ConfidenceStats::default();
    for i in 0..20 {
        low.record(if i % 2 == 0 { 100 } else { 900 }, &p);
    }
    assert_eq!(verdict(&low, &p), Verdict::Low);
}

#[test]
fn token_prob() {
    let logits = [0.0f32, 0.0, 0.0, 0.0];
    assert_eq!(token_prob_milli(&logits, 1), 250);
    assert!(token_prob_milli(&[10.0, 0.0], 0) > 990);
    assert_eq!(token_prob_milli(&[1.0], 5), 0);
}

/// Opt-in (2026-12-01): the REAL model vocabulary, one GGUF token per line
/// in id order (`ANSWER_POLICY_VOCAB=<file>`; extract from the Qwen GGUF).
/// Pins the board case and counts false alarms on correctly spelled
/// questions.  Skips when the variable is unset (CI has no model).
#[test]
fn real_vocab_board_case_and_false_alarms() {
    let Ok(path) = std::env::var("ANSWER_POLICY_VOCAB") else {
        return;
    };
    let text = std::fs::read_to_string(path).expect("vocab file");
    let words: Vec<(u32, Vec<u8>)> = text
        .lines()
        .enumerate()
        .filter_map(|(i, l)| {
            let b = l.as_bytes();
            b.strip_prefix("Ġ".as_bytes())
                .map(|w| (i as u32, w.to_vec()))
        })
        .collect();
    let l = Lexicon::build(
        words
            .iter()
            .map(|(i, w)| (*i, w.as_slice()))
            .chain(supplement_words(include_str!(
                "../assets/answer_policy_words.txt"
            ))),
    );
    let p = Policy::DEFAULT;
    let q = b"ehat is porsatte cancer?";
    assert_eq!(
        apply(q, &check_prompt(q, &l, &p)),
        "what is prostate cancer?"
    );
    let clean = [
        "what is prostate cancer?",
        "what are the symptoms of hypertension and hypotension?",
        "how does metformin lower blood glucose?",
        "explain the difference between systolic and diastolic pressure",
        "what is the normal oxygen saturation for adults?",
        "how do I connect to wifi?",
        "show me the network status",
        "what is atrial fibrillation?",
        "list the side effects of ibuprofen",
        "what causes pneumonia in elderly patients?",
        "how do I export recordings to a usb drive?",
        "what does tachycardia mean?",
        "summarize the latest audit log entries",
        "what is chemotherapy?",
        "explain radiotherapy for breast cancer",
    ];
    let mut alarms = 0;
    for c in clean {
        let f = check_prompt(c.as_bytes(), &l, &p);
        if !f.is_empty() {
            alarms += 1;
            eprintln!("FALSE ALARM: {c} -> {}", apply(c.as_bytes(), &f));
        }
    }
    eprintln!("false alarms: {alarms}/{}", clean.len());
    let typos = [
        ("what is diabtes?", "what is diabetes?"),
        ("symptons of pnuemonia", "symptoms of pneumonia"),
    ];
    for (t, want) in typos {
        let got = apply(t.as_bytes(), &check_prompt(t.as_bytes(), &l, &p));
        assert_eq!(got, want);
    }
    assert_eq!(alarms, 0, "false alarms on correctly spelled questions");
}

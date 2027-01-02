pub mod agent_audit;
pub mod agent_audit_format;
pub mod agent_cmd_bridge;
pub mod agent_control;
pub mod agent_genesis;
// Agent channels (2026-12-17): RAM message queues between agents, pure.
pub mod agent_channel;
pub mod agent_loop;
pub mod agent_loop_svc;
pub mod agent_manifest;
pub mod agent_plan;
// What a model may say after a plan turn (2026-12-22), pure.
pub mod agent_registry;
pub mod agent_router;
pub mod agent_runtime;
pub mod agent_skills;
pub mod agent_tag_scanner;
pub mod agent_tools;
pub mod agent_ui;
pub mod agentic_seed;
pub mod ai_memory;
pub mod ai_memory_format;
pub mod allocator;
pub mod arabic;
pub mod attestation;
pub mod audio_out;
pub mod audit;
pub mod audit_path;
pub mod audit_record;
pub mod auth;
pub mod autonomous;
pub mod autonomous_parser;
pub mod barcode;
pub mod barcode_draw;
#[cfg(feature = "micropython")]
pub mod barcode_ffi;
pub mod barcode_scan;
pub mod bmp;
pub mod boot_stack_layout;
pub mod bootinfo;
pub mod branding;
pub mod busy_cancel_latch;
pub mod camstream;
#[cfg(feature = "micropython")]
pub mod capture_ffi;
#[cfg(feature = "cert-bundle")]
pub mod cert_bundle_svc;
#[cfg(feature = "cert-bundle")]
pub mod cert_sync_policy;
pub mod cgraph;
pub mod cgraph_npu;
pub mod cli;
pub mod cloud_storage;
pub mod compliance;
pub mod console_line;
pub mod console_log;
pub mod console_predicates;
pub mod console_shell;
pub mod console_view;
pub mod conv_im2col;
pub mod cpu_boost;
pub mod crypto;
pub mod crypto_backend;
pub mod crypto_kat;
pub mod crypto_policy;
pub mod data_class;
pub mod det_caption;
pub mod det_decode;
pub mod det_pipeline;
pub mod det_seg;
pub mod det_tiles;
pub mod plan_summary;
// Agent loop bench scoring (2026-12-18), pure; `agent loop bench` uses it.
pub mod loop_bench;
// One long job on an idle worker core, not waited for (2026-12-19).
pub mod bg_job;
// Real-time detection glue + `detect` verb (2026-12-09).
pub mod det_args;
pub mod det_log;
pub mod det_log_svc;
pub mod det_cli;
pub mod det_svc;
pub mod device_identity;
pub mod dhcp;
pub mod dhcp_wire;
/// Text of HTML, Word and PowerPoint files (2026-12-29).
pub mod doc_ask;
pub mod doc_cli;
#[cfg(feature = "micropython")]
pub mod doc_ffi;
pub mod doc_line;
pub mod doc_text;
#[cfg(feature = "example-apps")]
pub mod example_apps;
/// HTML pages as pictures (2026-12-29): pure leaves + the natives of
/// `gui.Browser`.
#[cfg(feature = "micropython")]
pub mod html_ffi;
#[cfg(feature = "micropython")]
pub mod html_page;
#[cfg(feature = "micropython")]
pub mod html_url;
/// Text of PDF files (2026-12-28): pure leaves + the `pdf` console verb.
pub mod inflate;
pub mod pdf_cli;
pub mod pdf_fetch;
#[cfg(feature = "micropython")]
pub mod pdf_ffi;
pub mod pdf_text;
pub mod pdf_url;
#[cfg(feature = "micropython")]
pub mod png_dec;
pub mod png_enc;
pub mod qr_read;
/// Second HDMI output as a screen an app draws on (2026-12-18).
pub mod screen2;
pub mod screen_capture;
pub mod screen_rec_fmt;
pub mod screen_rec_pace;
pub mod user_cli;
pub mod user_store;
pub mod user_store_codec;
// USB MTP recording export (2026-11-16, plan 2): pure leaves; the service
// and its console verbs come with them under the same feature.
#[cfg(feature = "usb-mtp")]
pub mod cms_env;
#[cfg(all(feature = "usb-mtp", feature = "cert-bundle"))]
pub mod cms_recipients;
pub mod lock_screen;
pub mod mdm_svc;
#[cfg(feature = "cert-bundle")]
pub mod mdm_sync;
#[cfg(feature = "usb-mtp")]
pub mod mtp_bulk;
#[cfg(feature = "usb-mtp")]
pub mod mtp_proto;
#[cfg(feature = "usb-mtp")]
pub mod usb_export;
#[cfg(all(feature = "usb-mtp", feature = "cert-bundle"))]
pub mod usb_export_cert;
#[cfg(feature = "usb-mtp")]
pub mod usb_export_cli;
#[cfg(feature = "usb-mtp")]
pub mod usb_export_rules;
/// Mass storage over bulk: CBW/CSW <-> msc_scsi <-> usb_export (2026-11-21).
#[cfg(feature = "usb-mtp")]
pub mod usb_msc_transport;
/// MTP over bulk: packets <-> responder, resumable object reads (plan 3 Task 4).
#[cfg(feature = "usb-mtp")]
pub mod usb_mtp_transport;
#[cfg(feature = "usb-mtp")]
pub mod usb_role;
/// Type-C role glue over the FUSB302 (2026-11-16, plan 3 Task 2): board-only.
#[cfg(all(feature = "usb-mtp", feature = "board-orangepi-5b"))]
pub mod usb_role_svc;
/// Bounded X.509 metadata: USB certificate recipients (`usb-mtp`) and the
/// renewed TLS identity's validity window (`device_identity`, Plan D Task 3).
#[cfg(feature = "cert-bundle")]
pub mod x509_cert_info;
/// Kernel layer for the trust-bundle mTLS client policy (2026-12-01).
#[cfg(feature = "cert-bundle")]
pub mod zt_bundle;
/// Pure zero-trust mTLS client policy decision from the trust bundle (2026-12-01).
pub mod zt_policy;
// Safety link, host side (2026-11-21, feature `safety-link`): pure leaves
// `safety_stream` (UART framing, shared with tools/safety_mcu_emu) and
// `safety_host` (link model + render report), glue `safety_link_svc`.
// Redundancy group (2026-12-09, feature `redundancy-group`): pure leaf
// `group_store` (stored vote/log formats, member by address), glue
// `group_svc`, transport `group_net`; protocol in crates/nxgroup.
#[cfg(feature = "redundancy-group")]
pub mod group_net;
#[cfg(feature = "redundancy-group")]
pub mod group_peer_hw;
#[cfg(feature = "redundancy-group")]
pub mod group_store;
#[cfg(feature = "redundancy-group")]
pub mod group_svc;
#[cfg(feature = "safety-link")]
pub mod safety_host;
#[cfg(feature = "safety-link")]
pub mod safety_link_svc;
#[cfg(feature = "safety-link")]
pub mod safety_stream;
/// Sign-in window texts + form rules (2026-11-16, plan 3 Task 6): pure.
#[cfg(feature = "usb-mtp")]
pub mod usb_share_ui;
#[cfg(feature = "usb-mtp")]
pub mod zip_aes;
// USB read-only drive (2026-11-21): kept after `zip_aes`, apart from the
// safety_* group (rustfmt would otherwise sort it back above `safety_host`).
/// Emulated read-only exFAT volume for the USB drive (2026-11-21): pure.
#[cfg(feature = "usb-mtp")]
pub mod exfat_view;
/// USB Mass Storage Bulk-Only Transport + read-only SCSI target (2026-11-21): pure.
#[cfg(feature = "usb-mtp")]
pub mod msc_scsi;
// Medical protocol codecs are feature-gated (IEC 62304 §5.5.2 unit-verification
// traceability: a non-medical image must not link the medical attack surface).
// `dicom_geom` (pixel-geometry validation used by the generic image pipeline)
// and `omop`/`medimg` stay unconditional — they carry no wire protocol.
#[cfg(feature = "dicom")]
pub mod dicom;
// `dicom_file` (2026-12-12: Part 10 header, stored-object decode, C-FIND
// matching) is a pure leaf with no wire protocol either; medimg's decode
// path uses it in every build.
pub mod dicom_file;
pub mod dicom_geom;
/// What a modality reports about its exams, tied to those orders
/// (2026-12-23).
#[cfg(all(feature = "dicom", feature = "mllp"))]
pub mod dicom_mpps;
/// DICOM worklist items from the kept HL7 orders (2026-12-13): needs the
/// DICOM listener and the store the MLLP listener keeps.
#[cfg(all(feature = "dicom", feature = "mllp"))]
pub mod dicom_mwl;
#[cfg(feature = "dicom")]
pub mod dicom_scp;
pub mod disk_crypto;
pub mod dns;
pub mod dram_size;
#[cfg(feature = "driver-modules")]
pub mod driver_cli;
pub mod driver_module;
#[cfg(feature = "driver-modules")]
pub mod driver_service;
pub mod ech;
pub mod editor;
pub mod editor_ai;
pub mod efs2_siv;
pub mod el1_module;
#[cfg(feature = "driver-modules")]
pub mod el1_service;
pub mod elf;
pub mod error;
pub mod fault;
pub mod fault_policy;
#[cfg(feature = "fhir-r4")]
pub mod fhir;
#[cfg(feature = "fhir-r4")]
pub mod fhir_profile;
/// Patient data over FHIR shaped to US Core (2026-12-12): pure leaf over
/// the HL7 store + the routes.  Needs the MLLP listener, which owns the
/// store; every medical bundle has both.
#[cfg(all(feature = "fhir-r4", feature = "mllp"))]
pub mod fhir_uscore;
#[cfg(all(feature = "fhir-r4", feature = "mllp"))]
pub mod fhir_uscore_svc;
pub mod firewall;
pub mod font;
pub mod font_cli;
pub mod font_lib;
pub mod font_pack;
pub mod font_raster;
pub mod font_smooth;
pub mod font_text;
pub mod frame_allocator;
pub mod frontmatter;
pub mod fs;
pub mod fs_acl;
pub mod fs_write_policy;
// What persistence-OFF allows and shows (pure leaf, 2026-11-27).
pub mod device_seed;
pub mod fw_config;
pub(crate) mod gl_mipmap;
pub mod glaccel;
pub mod gles2;
pub mod glsl;
pub mod glsw;
pub mod graph;
pub mod grpc;
pub mod grpc_client;
pub mod gui_templates;
pub mod handbook;
pub mod handbook_data;
pub mod highdram;
#[cfg(feature = "hl7-v2")]
pub mod hl7;
#[cfg(feature = "hl7-v2")]
pub mod hl7_msg;
#[cfg(feature = "hl7-v2")]
pub mod hl7_store;
pub mod hpack_huffman;
pub mod hpack_int;
pub mod hpke;
pub mod http2;
pub mod http3;
pub mod http3_client;
/// HTTP status-line parser (pure; Task 2 review M7, 2026-11-26).
pub mod http_status_line;
pub mod https;
pub mod https_client;
pub mod hw_bus;
pub mod hw_bus_ffi;
pub mod hw_bus_policy;
pub mod hybrid_sig;
pub mod identity_material;
#[cfg(feature = "ieee-11073")]
pub mod ieee11073;
/// 20601 observation decode + bounded RAM store of recent measurements
/// (2026-12-12).
#[cfg(feature = "ieee-11073")]
pub mod ieee11073_cli;
#[cfg(feature = "ieee-11073")]
pub mod ieee11073_obs;
#[cfg(feature = "ieee-11073")]
pub mod ieee11073d;
#[cfg(feature = "micropython")]
pub mod img_ffi;
pub mod img_ops;
pub mod interaction_backup;
pub mod interaction_log;
pub mod interaction_svc;
pub mod interaction_text;
pub mod interrupts;
pub mod io_collector_pick;
#[cfg(feature = "io-log-backup")]
pub mod io_store_dev;
pub mod ipc;
pub mod jack_sink;
pub mod jpeg;
pub mod json_choice;
pub mod json_lite;
pub mod key_hierarchy;
pub mod keystore;
pub mod kv_prefix_store;
pub mod kv_raw_region;
pub mod kv_snapshot;
pub mod kv_snapshot_persist;
pub mod live_content;
pub mod llm_attn;
pub mod llm_budget;
pub mod llm_classifier_fit;
pub mod llm_codec;
pub mod llm_crc32;
pub mod llm_engine;
pub mod llm_fuse_plan;
#[cfg(feature = "llm-gguf-direct")]
pub mod llm_gguf;
#[cfg(feature = "llm-gguf-direct")]
pub mod llm_gguf_pack;
pub mod llm_model_arch;
pub mod llm_moe;
pub mod llm_moe_cache;
pub mod llm_numerics;
pub mod llm_pack_header;
pub mod llm_planner_select;
pub mod llm_prefetch;
pub mod llm_q2s;
pub mod llm_q3s;
pub mod llm_q8;
pub mod llm_remote;
pub mod llm_runtime;
pub mod llm_sample;
pub mod llm_stage_pack;
pub mod llm_ternary;
pub mod llm_tokenizer;
pub mod llm_vision;
pub mod llm_weight_source;
pub mod llm_workers;
pub mod logging;
pub mod markdown;
pub mod medical_catalog;
pub mod medical_config;
pub mod medical_edit;
pub mod medical_intent;
pub mod medical_pipeline;
pub mod medical_policy;
pub mod medical_route;
pub mod medical_settings;
pub mod medical_units;
pub mod medimg;
pub mod mem_advice;
pub mod mem_guard;
pub mod mem_pools;
pub mod mem_report;
pub mod memory;
#[cfg(feature = "memory-agent")]
pub mod memory_agent;
pub mod nxui_script;
pub mod persistence_policy;
/// Pure leaf: Python / Rust syntax highlighting for the console editor.
pub mod startup_cli;
// Bluetooth Low Energy (2026-12-19): service + console verb over crates/nxbt.
#[cfg(feature = "bluetooth")]
pub mod bt_cli;
#[cfg(feature = "micropython")]
pub mod bt_ffi;
#[cfg(feature = "bluetooth")]
pub mod bt_policy;
#[cfg(feature = "bluetooth")]
pub mod bt_svc;
pub mod startup_conf;
// How the OS treats a vendor's app, and the state it keeps (2026-12-25).
pub mod app_profile;
pub mod app_state;
pub mod app_state_policy;
pub mod syntax;
pub mod tcp_timers;
pub mod udp_mailbox;
#[cfg(feature = "micropython")]
pub mod ui_engine;
#[cfg(feature = "micropython")]
pub mod ui_ffi;
pub mod ui_frame;
pub mod ui_layout;
pub mod ui_markup;
pub mod ui_overlay;
pub mod ui_runtime;
pub mod ui_view3d;
// Pixel record, atlas and THE colour definition of the textured view3d
// models (2026-12-13); shared by the CPU path and the Mali shade shader.
pub mod unifont;
// Glue: per-model cache, row bands on the worker pool, whole-row writes.
pub mod view3d_draw;
pub mod view3d_shade;
#[cfg(feature = "wasm-apps")]
pub mod wasi_shim;
#[cfg(feature = "wasm-apps")]
pub mod wasm_app;
pub mod world_device;
pub mod world_device_svc;
pub mod world_diff;
pub mod world_fact;
pub mod world_features;
pub mod world_sim;
pub mod world_state;
pub mod world_stats;

// When micropython is built WITHOUT memory-agent, the C port still references
// these FFI symbols; provide no-op stubs so the link succeeds and the agent
// stays genuinely optional.
#[cfg(all(feature = "micropython", not(feature = "memory-agent")))]
#[no_mangle]
pub unsafe extern "C" fn nexusai_memagent_register_region(
    _tag: *const u8,
    _tag_len: u32,
    _base: u64,
    _end: u64,
) -> i32 {
    0
}

#[cfg(all(feature = "micropython", not(feature = "memory-agent")))]
#[no_mangle]
pub unsafe extern "C" fn nexusai_memagent_set_activity(_code: u32) {}
pub mod answer_policy;
// The signed digest of a Python app's code (2026-12-24), pure.
pub mod app_code;
// A signed Python app and the script ids of apps and drivers (2026-12-24).
pub mod app_identity;
pub mod app_ids;
pub mod block_dev;
pub mod int8_sym_quant;
#[cfg(feature = "medical-remote")]
pub mod lab_ref;
#[cfg(feature = "medical-remote")]
pub mod med_agent;
#[cfg(feature = "medical-remote")]
pub mod med_agent_svc;
/// Which signed app, and whether the agent, may use patient records at which
/// hospital server (2026-12-24): rules, saved approvals + gate, console verb.
#[cfg(feature = "medical-remote")]
pub mod med_app;
#[cfg(feature = "medical-remote")]
pub mod med_app_cli;
#[cfg(feature = "medical-remote")]
pub mod med_app_svc;
/// The agent in front of patient records and results (2026-12-24, pure).
#[cfg(feature = "medical-remote")]
pub mod med_ask;
#[cfg(feature = "medical-remote")]
pub mod med_ask_svc;
pub mod med_chan;
pub mod med_chan_svc;
/// One connection to a hospital's server (2026-12-23): keys, TLS, MLLP, HTTPS,
/// SMART sign-in; shared by reading and sending.
#[cfg(feature = "medical-remote")]
pub mod med_link;
pub mod med_py;
/// Read-only access to a hospital's FHIR / HL7 servers (2026-12-23): rules,
/// network + keys + switch, console verb.
#[cfg(feature = "medical-remote")]
pub mod med_remote;
#[cfg(feature = "medical-remote")]
pub mod med_remote_cli;
#[cfg(feature = "medical-remote")]
pub mod med_remote_svc;
/// Sending released device measurements to a hospital's EHR (2026-12-23): the
/// entries, the code table and which readings may be offered.
#[cfg(feature = "medical-send")]
pub mod med_send;
/// The `medical send` command and its questions.
#[cfg(feature = "medical-send")]
pub mod med_send_cli;
/// The FHIR patient search, the transaction and its answer.
#[cfg(feature = "medical-send")]
pub mod med_send_fhir;
/// The patient check, the release questions and what became of each send.
#[cfg(feature = "medical-send")]
pub mod med_send_flow;
/// Who and what may send, in which order it is checked, and what is shown.
#[cfg(feature = "medical-send")]
pub mod med_send_gate;
/// The HL7 result message and its acknowledgement.
#[cfg(feature = "medical-send")]
pub mod med_send_hl7;
/// State, files, connections and audit of `medical send`.
#[cfg(feature = "medical-send")]
pub mod med_send_svc;
pub mod metrics;
pub mod mgmt_api;
pub mod miot;
#[cfg(feature = "mllp")]
pub mod mllp;
#[cfg(feature = "mllp")]
pub mod mllpd;
pub mod monitor_sources;
pub mod net;
pub mod net_conf;
pub mod net_policy;
pub mod net_route;
pub mod netcfg;
pub mod ntp;
pub mod nxgraph;
pub mod nxgraph_npu;
pub mod nxss_emu;
pub mod nxss_host;
pub mod nxss_proto;
pub mod nxss_text;
pub mod omop;
pub mod onnx;
pub mod openvino;
pub mod ops_bundle;
pub mod ota;
pub mod ota_artifact;
pub mod ota_bcb_io;
pub mod ota_boot_reconcile;
pub mod ota_doorbell;
pub mod ota_doorbell_gate;
pub mod ota_doorbell_plan;
pub mod ota_health;
pub mod ota_probation;
pub mod ota_required_mask;
pub mod rec_fmt;
/// The one table of them, and their rows.
pub mod refusal_svc;
/// Repeated refusals of a script as one audit row with a count (2026-12-24).
pub mod refusals;
pub mod sensor_bind;
pub mod sensor_profile;
pub mod sensor_svc;
pub mod sensor_wizard;
/// NXSS sensor stream protocol (2026-11-30): pure wire format of the
/// universal sensor driver; no transport yet.
/// Sensor source service (2026-11-30): NXSS session -> vitals bus.
/// USB serial framework, part 1: CDC ACM recognition + control requests.
pub mod usb_cdc_acm;
/// USB PHDC (class 0x0F) recognition + 20601 bulk framing, pure leaf
/// (2026-12-12); no xHCI data path yet.
pub mod usb_phdc;

// RFC 0002 Phase 4: measured-boot handoff format, shared with the RK3588
// first-stage skeleton (single source of truth lives in the skeleton tree;
// this include keeps kernel, skeleton, and host tests on the same bytes).
#[path = "../../boot/rk3588-skeleton/src/measurement.rs"]
pub mod boot_measurement;
// RK3588 DW-WDT + global-reset register facts, shared with the first stage
// and the host tests (FAULT 2026-09-29; same single-source pattern as
// boot_measurement above).  Pure constants — compiled on every target.
#[path = "../../boot/rk3588-skeleton/src/wdt_regs.rs"]
pub mod wdt_regs;
// RFC 0002 Phase 3: A/B boot-control block (BCB) — the 512-byte sector at
// LBA 16383 the kernel doorbell (`ota_doorbell`) stages/confirms so the
// skeleton can pick the boot slot BEFORE the kernel runs.  Same sharing
// contract as boot_measurement above: bootctl.rs is the single source of
// truth, included identically by the skeleton (`mod bootctl`) and the host
// test suite.  This include finally makes the claim in bootctl.rs's header
// comment true.
#[path = "../../boot/rk3588-skeleton/src/bootctl.rs"]
pub mod boot_control;
pub mod demo_stream_fmt;
pub mod demo_stream_hd;
pub mod endo_demo;
pub mod int8_gemm;
pub mod iommu;
pub mod iommu_caps;
pub mod live_pane;
pub mod live_pane_svc;
pub mod par_membench;
pub mod par_slot;
pub mod pcm;
pub mod pcm_ring;
// Spoken turns for NXUI say:/listen: (2026-12-02).
pub mod plan_bench_corpus;
pub mod plan_grammar;
pub mod plan_template;
pub mod pointer_idle;
pub mod power;
/// PQC-4a (2026-10-11): FIPS 204 ML-DSA-65 verification for hybrid OTA signatures.
pub mod pqc_sig;
pub mod private_line;
pub mod process;
pub mod process_launch;
pub mod prompt_cache;
pub mod prompts;
pub mod protobuf;
pub mod py_names;
pub mod py_signature;
pub mod python;
pub mod q4_gemm;
pub mod qos_cli;
pub mod quic_conn;
pub mod quic_frame;
pub mod quic_packet;
pub mod quic_tls;
pub mod rag;
pub mod rag_chunker;
pub mod rag_kg;
pub mod rbac;
pub mod recovery_engine;
/// What a clinician sees and types before an app's results are sent
/// (2026-12-24), and its screen, keyboard and serial line.
#[cfg(feature = "medical-send")]
pub mod release_panel;
#[cfg(feature = "medical-send")]
pub mod release_panel_ui;
pub mod render3d;
pub mod repl_block;
pub mod req_buf;
pub mod resource;
pub mod rng;
pub mod rtos;
#[cfg(feature = "rtos-el0-test")]
pub mod rtos_el0_test;
pub mod rtos_service;
pub mod sandbox;
pub mod scheduler;
pub mod screensaver;
/// Idle-screen screensaver policy (2026-12-06): pure leaf, glue is
/// `screensaver::idle_tick`.
pub mod screensaver_idle;
/// Whose link, camera and theme an interpreter reset may touch (2026-12-24).
pub mod script_marks;
pub mod security;
pub mod security_config;
pub mod server_pin;
pub mod server_pin_saved;
pub mod session;
pub mod session_deadline;
pub mod sftp;
pub mod signed_conf;
pub mod signed_conf_format;
pub mod skaccel;
#[cfg(feature = "smart-on-fhir")]
pub mod smart_auth;
/// Access tokens from the hospital's SMART authorization server
/// (2026-12-23): strict JSON reader with exact integers.
#[cfg(feature = "smart-on-fhir")]
pub mod smart_json;
/// The rules: settings file, who needs a token, claims, scopes (pure).
#[cfg(feature = "smart-on-fhir")]
pub mod smart_rs;
/// Installed settings file, clock, audit rows and the one check the FHIR
/// routes call.  Needs the routes (`fhir_uscore_svc`), so the same features.
#[cfg(all(feature = "smart-on-fhir", feature = "mllp"))]
pub mod smart_rs_svc;
/// The signature on an access token, over a pinned key (pure).
#[cfg(feature = "smart-on-fhir")]
pub mod smart_sig;
pub mod smp;
pub mod speech_endpoint;
pub mod speech_gate;
pub mod speech_policy;
pub mod speech_turn;
pub mod ssh;
pub mod ssh_auth_format;
pub mod ssh_crypto;
pub mod sshd;
pub mod sshd_throttle;
#[cfg(feature = "micropython")]
pub mod sso_ffi;
pub mod storage;
#[cfg(feature = "stt")]
pub mod stt_engine;
#[cfg(feature = "stt")]
pub mod stt_infer;
#[cfg(feature = "stt")]
pub mod stt_mel;
#[cfg(feature = "stt")]
pub mod stt_pack_header;
#[cfg(feature = "stt")]
pub mod stt_tokenizer;
pub mod supervisor;
pub mod svc;
pub mod svc_policy;
pub mod synth_gate;
pub mod syscall;
pub mod taskgraph;
pub mod tcp_window;
pub mod time_civil;
pub mod time_policy;
pub mod time_service;
pub mod tls;
pub mod tls_client;
pub mod tls_cv_verify;
pub mod tls_hello_ext;
pub mod tls_pinfile;
/// PQC-3 (2026-10-10): hybrid X25519MLKEM768 key agreement (RFC 10024).
pub mod tls_pqc;
pub mod tool_registry;
pub mod tts_engine;
pub mod tts_infer;
pub mod tts_ops;
pub mod tts_pack_header;
pub mod tts_text;
pub mod uaccess;
#[cfg(feature = "stt")]
pub mod wav;
// wcwidth-approximation display-width + UTF-8 boundary helpers for the
// console cursor math and the output pager (2026-10-27, i18n W1).
pub mod unicode_width;
pub mod video;
pub mod vision_preprocess;
/// Vitals glue (2026-11-04, medical GUI Task 7): live catalog + bus + sim
/// behind one core-0 lock; `vitals` / `monitor` console verbs.
pub mod vitals;
pub mod vitals_bus;
pub mod vitals_events;
pub mod vitals_sim;
pub mod vitals_trend;
pub mod vm;
pub mod wallclock;
pub mod weather;
pub mod web_search;
pub mod webhook;
pub mod webhook_registry;
pub mod wifi_saved;
pub mod wifi_svc;
pub mod wifi_ux;
pub mod wm;
pub mod workflow_file;
// Agent packages (2026-12-06): `nxpackage/1` manifest (pure) and the policy
// decision it carries (pure).  Glue: agent_registry, cli.rs `agent package`.
pub mod agent_policy;
pub mod package_file;
pub mod ws;
/// Server certificate chain validation for the outbound TLS client
/// (2026-12-06): pure leaf, anchors come from `server_pin` (kind 3).
pub mod x509_chain;
pub mod x509_spki;

pub mod cpufeatures;
pub mod psci;

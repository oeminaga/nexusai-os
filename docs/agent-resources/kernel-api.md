# Kernel API Reference for Agents

All capabilities exposed to a MicroPython agent are registered through
`MP_REGISTER_MODULE` in `micropython_port/nexusai_mp.c`. The Rust side lives
in `src/kernel/python.rs` (FFI shims) and the corresponding kernel module.

Names prefixed with an underscore are private kernel modules — agents
should normally import the friendlier high-level wrapper in
`micropython_port/agent_os.py` or the per-domain Python helpers
(`langchain.py`, `pip.py`, `gui.py`, etc.) rather than calling the `_*`
modules directly.

## Inference

| Module | High-level wrapper | Notes |
|--------|--------------------|-------|
| `_llm` | — | `chat` / `vision_chat` follow `llm priority`: local model or remote endpoint (the remote path passes the HIPAA gate). `_llm.is_remote_active()` tells which. |
| `_openvino` | — | `ov.Core`-style API; returns placeholder results (ai-runtime-03). |
| `_npaccel` | `numpy` shim | INT8 / Q4 matvec, dispatched to NPU when available. |
| `_skaccel` | `sklearn` / `skimage` / `scipy` shims | Lightweight classical-ML primitives. |
| `onnx` | — | ONNX Runtime entry-point. |

## Storage and memory

| Module | Purpose |
|--------|---------|
| `_memory` | Encrypted per-user KV store. PHI flag and TTL supported. |
| `_rag` | Hybrid vector/graph index. `index_text`, `query`, `query_graph`, `save`, `load`. |
| `_os` | Filesystem helpers: `read_text`, `write_text`, `listdir`. Subject to path-traversal checks. |

## I/O and clinical messaging

| Module | Purpose |
|--------|---------|
| `_gui` | Window manager FFI. Use `gui.py` widgets, not the raw module. |
| `_fhir` | FHIR R4 JSON builders. |
| `_hl7` | HL7 v2.5.1 pipe-delimited builder. |
| `_mllp` | MLLP framing for HL7 (`wrap`, `build_ack`); no sender. |
| `_dicom` | PDU builders only: `build_associate_rq`, `build_cecho_rq`. Parsers and kept data go through `_medchan.proto` (use the `dicom` shim). |
| `_ieee11073` | IEEE 11073 device data model. |
| `_medimg` | create / grayscale / blur / sobel_edges, encrypt / decrypt / hash, dims, dicom_parse. No DICOM write. |

## Networking

| Module | Purpose |
|--------|---------|
| `_net` | `_net.ip_address()` — current IPv4 address or None. No socket API. |
| `_wlan` | Wi-Fi management. |
| `_webhook` (`webhook` shim) | Outbound webhooks with TLS 1.3 + HMAC. |

## Audit / security

| Module | Purpose |
|--------|---------|
| `_audit` (`audit` shim) | `_audit.count()`, `_audit.log(action, resource, ok)` (agent action names only), `_audit.export(n)`. Never put PHI in `resource`. |
| `_crypto` (`hashlib` shim) | `_crypto.sha256(data)`, `_crypto.sha256_new()`, `_crypto.random_bytes(n)` (`os.urandom`). No other algorithm. |
| `_smart_auth` | SMART-on-FHIR backend-services helpers (JWT client assertion, token-response parsing). No step-up. |

## Sensors / capture

| Module | Purpose |
|--------|---------|
| `_camera` | Camera capture + frame buffer. |
| `_audio` | Audio capture + playback, `say`, `listen`. |
| `_time` | `_time.time()` (Unix seconds, 0 until the wall clock is set by RTC or SNTP), `_time.quality()` (0 unset, 1 rtc, 2 ntp, 3 manual), `_time.ticks_ms()` (monotonic), `_time.localtime()`. |

## Agent control

The `_agent` module exports exactly `run`, `ask` and `can_manage`. `_agent.run(cmd)` accepts a seven-command allow-list and requires the RbacChange capability, which the default script identity does not hold, so it is refused today (python.rs `nexusai_agent_run_command`). There is no background-job queue, autonomy-mode or action-recording API in Python.

## Complete FFI surface

<!-- BEGIN GENERATED: ffi-surface -->
Generated from `micropython_port/nexusai_mp.c` by `python3 tools/docs/doc_truth.py --emit`.
These are the only names the `_`-prefixed FFI modules export; any other attribute raises AttributeError.

| Module | Exported names |
|---|---|
| `_agent` | `ask`, `can_manage`, `run` |
| `_app` | `call` |
| `_audio` | `answer`, `headphone_detected`, `init`, `listen`, `play_start`, `play_stop`, `probe`, `read_samples`, `record_start`, `record_stop`, `rms`, `say`, `say_live`, `set_volume`, `speaking`, `state`, `wait`, `write_samples` |
| `_audit` | `count`, `export`, `log` |
| `_bt` | `call` |
| `_camera` | `close`, `demo_frame`, `demo_stream_blit`, `demo_stream_close`, `demo_stream_frame_index`, `demo_stream_info`, `demo_stream_open`, `demo_stream_read`, `display_frame`, `display_frame_fit`, `gl_clear`, `gl_clear_color`, `gl_draw_arrays`, `gl_get_size`, `gl_init`, `gl_is_active`, `gl_shutdown`, `gl_swap_buffers`, `gl_viewport`, `gpu_3d_probe`, `gpu_3d_resource_probe`, `gpu_3d_status`, `hdmi_connected`, `info`, `mjpeg_demo_stream_open`, `mjpeg_stream_blit`, `mjpeg_stream_close`, `mjpeg_stream_commit`, `mjpeg_stream_open`, `mjpeg_stream_switch_to_demo`, `mjpeg_stream_upload`, `open`, `open_hdmi`, `open_usb`, `raw_stream_blit`, `raw_stream_close`, `raw_stream_commit`, `raw_stream_open`, `raw_stream_upload`, `read`, `read_usb`, `setting`, `src_info`, `stream`, `stream_mjpeg`, `stream_worker_has_frames`, `sw_render_cube`, `usb_present`, `use_usb` |
| `_crypto` | `random_bytes`, `sha256`, `sha256_new` |
| `_dicom` | `build_associate_rq`, `build_cecho_rq` |
| `_display` | `info`, `modes`, `policy`, `screen2_blit`, `screen2_fill`, `screen2_flip`, `screen2_info`, `screen2_set_mode`, `screen2_text`, `set_mode` |
| `_doc` | `fetch`, `info`, `part`, `picture` |
| `_fhir` | `build_bundle`, `build_observation` |
| `_firewall` | `add_rule`, `default_policy`, `enable_rule`, `flush`, `is_enabled`, `remove_rule`, `rule_count`, `set_default_drop`, `set_enabled` |
| `_genesis` | `env_create`, `env_list`, `env_spawn` |
| `_graph` | `bfs`, `build`, `free`, `shortest_path`, `topo` |
| `_gui` | `active_window`, `add_icon`, `add_window`, `advance_frame`, `anim_offsets`, `anim_start`, `anim_tick`, `apply_custom_theme`, `barcode_matrix`, `begin_frame`, `clear`, `close_window`, `content_padding`, `cursor_overlay_clear`, `cursor_overlay_move`, `cursor_overlay_reset`, `cycle_theme`, `deactivate_custom_theme`, `display_refresh_hz`, `do_not_interrupt`, `drag_delta`, `draw_barcode`, `draw_button`, `draw_button2`, `draw_check`, `draw_hline`, `draw_live`, `draw_log_card`, `draw_metric_card`, `draw_progress`, `draw_raised`, `draw_rgb`, `draw_rows_card`, `draw_shadow`, `draw_sunken`, `draw_text`, `draw_text_font`, `draw_vline`, `end_frame`, `fill_gradient_v`, `fill_rect`, `fill_rounded_rect`, `focus_window`, `fonts`, `frame_rect`, `get_screen_size`, `get_theme_color`, `get_window_geom`, `grid_layout`, `hittest_add`, `hittest_begin`, `hittest_query`, `hwbar`, `hwbar_off`, `hwbar_paint`, `hwbar_setup`, `icon_count`, `idle_wait`, `init_custom_theme`, `is_holding`, `is_input_responsive`, `is_key_down`, `key_char`, `keys_at_open`, `live_run`, `mark_dirty`, `mark_live_video`, `message_box`, `monotonic_ms`, `monotonic_us`, `mouse`, `mouse_state_word`, `move_window`, `persistence_state`, `pop_key`, `record_user_action`, `remove_icon`, `resize_window`, `responsive_height`, `responsive_width`, `scan_barcode`, `scene_cache_valid`, `scene_restore_rect`, `scene_snapshot`, `scene_update_rect`, `screen_count`, `screen_h`, `screen_info`, `screen_w`, `screenshot`, `scroll_offset`, `scroll_push`, `scroll_set_max`, `scroll_tick`, `set_background_active`, `set_custom_theme_color`, `set_display`, `set_theme`, `set_window_title`, `text_width`, `text_width_font`, `theme_count`, `theme_set`, `touch_down`, `touch_move`, `touch_up`, `ui_close`, `ui_dirty`, `ui_draw_barcode`, `ui_focus`, `ui_get`, `ui_load`, `ui_node`, `ui_poll`, `ui_set`, `ui_set_frame`, `widget_cache_blit`, `widget_cache_capture`, `widget_cache_clear`, `widget_cache_hover`, `widget_cache_update_rect`, `window_count` |
| `_hl7` | `build_oru_r01` |
| `_html` | `call`, `fetch` |
| `_ieee11073` | `build_aarq`, `build_prst_measurements`, `build_rlrq` |
| `_img` | `absdiff`, `blur`, `caption`, `convert`, `crop`, `detect_off`, `detect_on`, `detect_status`, `detections`, `hist`, `resize`, `segmentation`, `threshold`, `usb_pair` |
| `_llm` | `chat`, `is_remote_active`, `set_host`, `set_priority`, `vision_chat` |
| `_machine` | `i2c_open`, `i2c_scan`, `i2c_xfer`, `spi_open`, `spi_xfer` |
| `_medchan` | `close`, `open`, `peers`, `proto`, `recv`, `send`, `status` |
| `_medimg` | `blur`, `create`, `decrypt`, `dicom_parse`, `dims`, `encrypt`, `free`, `grayscale`, `hash`, `sobel_edges` |
| `_memory` | `commit`, `count`, `forget`, `get`, `list`, `set` |
| `_mllp` | `build_ack`, `wrap` |
| `_net` | `ip_address` |
| `_npaccel` | `activate`, `clip_inplace`, `dot`, `elementwise`, `reduce`, `softmax` |
| `_omop` | `ddl_all_postgres`, `ddl_foreign_keys_postgres`, `fhir_condition_to_condition_occurrence_json`, `fhir_medication_to_drug_exposure_json`, `fhir_observation_to_measurement_json`, `fhir_patient_to_person_json`, `gender_concept_id`, `icd10cm_concept_id`, `loinc_concept_id`, `rxnorm_concept_id`, `snomed_condition_concept_id`, `unit_concept_id` |
| `_openvino` | `AUTO`, `CPU`, `CUMULATIVE_THROUGHPUT`, `HETERO`, `LATENCY`, `MULTI`, `NPU`, `THROUGHPUT`, `UNDEFINED`, `available_devices`, `clear_all`, `compile_model`, `create_request`, `infer`, `read_model`, `release_compiled`, `release_request`, `set_input` |
| `_os` | `copy`, `listdir`, `mkdir`, `open`, `read_text`, `remove`, `rename`, `rmdir`, `run`, `stat`, `write_text` |
| `_pdf` | `fetch`, `info`, `parts`, `picture`, `read` |
| `_rag` | `clear`, `count`, `index_text`, `load`, `query`, `query_graph`, `save` |
| `_resource` | `available`, `can_fit`, `can_launch` |
| `_skaccel` | `canny_nms_hyst`, `coo_to_csr`, `csr_dense_matmat`, `csr_dense_matvec`, `fft2_real`, `gauss_blur_u8`, `ifft2_real`, `kmeans_step`, `logistic_grad`, `model_saved`, `otsu_from_hist`, `pca_power_iter`, `read_signed_model`, `slic_step`, `sobel_u8`, `tree_best_split`, `warp_bilinear_u8`, `watershed` |
| `_skills` | `add`, `get`, `list`, `remove` |
| `_smart_auth` | `build_jwt_assertion`, `build_token_request_body`, `parse_access_token`, `parse_expires_in`, `parse_token_type` |
| `_sso` | `ask` |
| `_time` | `localtime`, `quality`, `sleep_ms`, `ticks_ms`, `time` |
| `_webhook` | `count`, `decrypt`, `encrypt`, `register`, `send`, `sign`, `unregister` |
| `_wlan` | `chipset`, `connect`, `connect_save`, `disconnect`, `forget`, `info`, `init`, `is_connected`, `mac_address`, `network_config`, `print_status`, `scan`, `set_mode`, `status`, `wait` |
<!-- END GENERATED: ffi-surface -->

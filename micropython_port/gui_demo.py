"""Compatibility wrapper for the shared gui_illustration dashboard."""

try:
    import gui_illustration as _gui_illustration
    _GUI_ILLUSTRATION_IMPORT_ERROR = None
except Exception as _gui_illustration_exc:
    _gui_illustration = None
    _GUI_ILLUSTRATION_IMPORT_ERROR = _gui_illustration_exc

import gui as _gui


WIDGET_DEMO_MARKER = "widget-studio-20260407"
wm = WIDGET_DEMO_MARKER
_FALLBACK_RUNTIME_MS = None


def _error_text(exc):
    try:
        text = repr(exc)
    except Exception:
        text = ""
    return text if text else "runtime error"


def _print_exception(exc, prefix):
    try:
        print(prefix + ":", _error_text(exc))
    except Exception:
        pass
    try:
        import sys as _sys
        try:
            _sys.print_exception(exc, _sys.stdout)
        except Exception:
            try:
                _sys.print_exception(exc)
            except Exception:
                pass
    except Exception:
        pass


def _run_fallback_demo(exc):
    app = _gui.App("Widget Studio Recovery", bg=_gui.color_blend(_gui.DESKTOP, _gui.WINDOW_BG, 48))
    pad = _gui.sc(24)
    panel_w = max(_gui.sc(360), app._screen_w - pad * 2)
    panel_h = max(_gui.sc(220), app._screen_h - pad * 2 - _gui.StatusBar.HEIGHT)
    panel = _gui.Panel(pad, pad, panel_w, panel_h, style='raised', bg=_gui.WINDOW_BG)
    title = _gui.Label(pad + _gui.sc(18), pad + _gui.sc(18), "Widget Studio recovery mode", fg=_gui.COL_TEXT, scale=_gui.ui_scale())
    subtitle = _gui.Label(pad + _gui.sc(18), pad + _gui.sc(40), "The main dashboard hit a setup error. A safe shell stayed alive instead.", fg=_gui.COL_TEXT_SEC, scale=_gui.ui_scale())
    detail = _gui.TextBox(pad + _gui.sc(18), pad + _gui.sc(72), max(_gui.sc(260), panel_w - _gui.sc(36)), _gui.sc(90), text="Recovered error\n%s" % _error_text(exc))
    exit_btn = _gui.Button(pad + _gui.sc(18), pad + panel_h - _gui.sc(54), _gui.sc(120), _gui.sc(30), "Exit", callback=lambda _b: app.stop(), bg=_gui.SHELL_THEME["warning"], fg=0xFF0A1424)
    retry_btn = _gui.Button(pad + _gui.sc(148), pad + panel_h - _gui.sc(54), _gui.sc(120), _gui.sc(30), "Retry", callback=lambda _b: app.stop(), bg=_gui.ACCENT, fg=_gui.WHITE)
    status = _gui.StatusBar(0, app._screen_h - _gui.StatusBar.HEIGHT, app._screen_w, text="Recovery shell active", bg=_gui.color_blend(_gui.COL_INPUT_BG, _gui.WINDOW_BG, 18), fg=_gui.COL_TEXT_SEC)
    app.add(panel)
    app.add(title)
    app.add(subtitle)
    app.add(detail)
    app.add(exit_btn)
    app.add(retry_btn)
    app.add(status)
    if _FALLBACK_RUNTIME_MS is not None:
        def _stop_recovery(_t):
            app.stop()
            return False

        app.add_timer(_gui.Timer(int(_FALLBACK_RUNTIME_MS), _stop_recovery, repeat=False))
    app.redraw()
    app.run()


def _missing_gui_illustration(*_args, **_kwargs):
    if _GUI_ILLUSTRATION_IMPORT_ERROR is not None:
        raise _GUI_ILLUSTRATION_IMPORT_ERROR
    raise RuntimeError("gui_illustration is unavailable")


if _gui_illustration is not None:
    run_video_player = _gui_illustration.run_video_player
    probe_video_player = _gui_illustration.probe_video_player
    probe_video_player_summary = _gui_illustration.probe_video_player_summary
    pv = _gui_illustration.pv

    run_dashboard = _gui_illustration.run_demo
    probe_demo_media_preview = _gui_illustration.probe_demo_media_preview
    probe_demo_media_preview_summary = _gui_illustration.probe_demo_media_preview_summary
    pm = _gui_illustration.pm
    probe_widget_tab_switch = _gui_illustration.probe_widget_tab_switch
    probe_widget_tab_switch_summary = _gui_illustration.probe_widget_tab_switch_summary
    pwt = _gui_illustration.pwt
    probe_widget_all_tabs = _gui_illustration.probe_widget_all_tabs
    probe_widget_all_tabs_summary = _gui_illustration.probe_widget_all_tabs_summary
    pwa = _gui_illustration.pwa
    probe_widget_interactions = _gui_illustration.probe_widget_interactions
    probe_widget_interactions_summary = _gui_illustration.probe_widget_interactions_summary
    pwi = _gui_illustration.pwi
    probe_widget_runtime = _gui_illustration.probe_widget_runtime
    probe_widget_runtime_summary = _gui_illustration.probe_widget_runtime_summary
    pwr = _gui_illustration.pwr
    probe_widget_dialog_frame = _gui_illustration.probe_widget_dialog_frame
    probe_widget_dialog_frame_summary = _gui_illustration.probe_widget_dialog_frame_summary
    pwd = _gui_illustration.pwd
else:
    run_video_player = _missing_gui_illustration
    probe_video_player = _missing_gui_illustration
    probe_video_player_summary = _missing_gui_illustration
    pv = _missing_gui_illustration
    run_dashboard = _missing_gui_illustration
    probe_demo_media_preview = _missing_gui_illustration
    probe_demo_media_preview_summary = _missing_gui_illustration
    pm = _missing_gui_illustration
    probe_widget_tab_switch = _missing_gui_illustration
    probe_widget_tab_switch_summary = _missing_gui_illustration
    pwt = _missing_gui_illustration
    probe_widget_all_tabs = _missing_gui_illustration
    probe_widget_all_tabs_summary = _missing_gui_illustration
    pwa = _missing_gui_illustration
    probe_widget_interactions = _missing_gui_illustration
    probe_widget_interactions_summary = _missing_gui_illustration
    pwi = _missing_gui_illustration
    probe_widget_runtime = _missing_gui_illustration
    probe_widget_runtime_summary = _missing_gui_illustration
    pwr = _missing_gui_illustration
    probe_widget_dialog_frame = _missing_gui_illustration
    probe_widget_dialog_frame_summary = _missing_gui_illustration
    pwd = _missing_gui_illustration


def run_widget_demo(test_hook=None):
    if _gui_illustration is None:
        if test_hook is not None:
            raise _GUI_ILLUSTRATION_IMPORT_ERROR
        _print_exception(_GUI_ILLUSTRATION_IMPORT_ERROR, "gui demo import recovery")
        return _run_fallback_demo(_GUI_ILLUSTRATION_IMPORT_ERROR)
    try:
        return _gui_illustration.run_widget_demo(test_hook=test_hook)
    except Exception as exc:
        _print_exception(exc, "gui demo runtime recovery")
        if test_hook is not None:
            raise
        return _run_fallback_demo(exc)


def run_demo(test_hook=None):
    return run_widget_demo(test_hook=test_hook)


run_dashboard = run_demo


def set_widget_runtime_autostop_ms(runtime_ms):
    global _FALLBACK_RUNTIME_MS
    _FALLBACK_RUNTIME_MS = runtime_ms
    if _gui_illustration is not None:
        _gui_illustration.WIDGET_RUNTIME_AUTOSTOP_MS = runtime_ms


if __name__ == "__main__":
    run_demo()

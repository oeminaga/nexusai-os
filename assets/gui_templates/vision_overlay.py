import ui
import _os
import cv2

_PATH = '{{save_path}}'
_NL = chr(10)
_T = r'''{{title}}'''

# Detection M1 (2026-12-09): the detector's frame with its layers drawn
# over it.  Only READS the service (`detect on` is a console action);
# settings change this window's own attributes, kept in _PATH.
_D = {'det': '1', 'seg': '0', 'txt': '0', 'mask': '0.4', 'text': 'top-left',
      'classes': 'object:#f80:0.25', 'segclasses': 'region:#0f0',
      'lbl_class': '1', 'lbl_score': '1', 'lbl_age': '0', 'period': '1000'}
_KEYS = ('det', 'seg', 'txt', 'mask', 'text', 'classes', 'segclasses',
         'lbl_class', 'lbl_score', 'lbl_age', 'period')


class _Go(Exception):
    pass


def _load():
    s = dict(_D)
    try:
        for ln in _os.read_text(_PATH).split(_NL):
            kv = ln.split('=', 1)
            if len(kv) == 2 and kv[0] in s:
                s[kv[0]] = kv[1].strip()
    except Exception:
        pass
    return s


def _save(s):
    try:
        _os.write_text(_PATH, ''.join([k + '=' + s[k] + _NL for k in _KEYS]))
        return 'Saved -> ' + _PATH
    except Exception as e:
        return 'Save error: ' + str(e)


def _q(v):
    return '"' + v.replace('"', '').replace(_NL, '') + '"'


def _video(s):
    ai = [t for t in ('det', 'seg', 'txt') if s[t] == '1']
    if not ai:
        return '  video #pane src=live ai=off h=320 label="Picture"\n'
    a = ' ai=' + _q(','.join(ai))
    if 'det' in ai:
        a += ' classes=' + _q(s['classes'])
        f = [n for n in ('class', 'score', 'age') if s['lbl_' + n] == '1']
        if f:
            a += ' label=' + _q(','.join(f))
    if 'seg' in ai:
        a += ' mask=' + s['mask'] + ' segclasses=' + _q(s['segclasses'])
    if 'txt' in ai:
        a += ' text=' + s['text']
    return '  video #pane src=live h=320' + a + '\n'


def _command(s):
    t = ','.join([k for k in ('det', 'seg', 'txt') if s[k] == '1']) or 'det'
    c = 'detect on model=<file> tasks=' + t
    if s['seg'] == '1':
        c += ' segmodel=<file>'
    if s['txt'] == '1':
        c += ' txtevery_ms=' + s['period']
    a, b = c, ' '
    if len(c) > 56:
        k = c.rfind(' ', 0, 56)
        a, b = c[:k], c[k + 1:]
    return a, b


def _floor(s):
    m = []
    if s['det'] == '1':
        for e in s['classes'].split(','):
            p = e.split(':')
            if len(p) == 3 and p[2]:
                m.append(p[2])
    lo = None
    for v in m:
        try:
            f = float(v)
        except ValueError:
            continue
        if lo is None or f < lo[0]:
            lo = (f, v)
    return (' shown at score >= ' + lo[1]) if lo else ''


def _state(s):
    try:
        st = cv2.detect_status()
    except Exception as e:
        return 'Detector: not available (' + str(e) + ')'
    if st['state'] == 'off':
        return 'Detector off - start it at the local console'
    if st['state'] == 'running':
        return 'Detector running: ' + str(st['detected']) + ' results' + _floor(s)
    return 'Detector ' + st['state'].upper().replace('_', ' ') + ': ' + str(st['reason'])


def _main(s, note, fallback=False):
    doc = ('window "' + _T + '" accent=blue\n' + _video(s)
           + '  label #state ' + _q(_state(s)) + '\n'
           + '  label #cmd ' + _q(_command(s)[0]) + '\n'
           + '  label #cmd2 ' + _q(_command(s)[1]) + '\n'
           + '  label #note ' + _q(note[:60]) + '\n'
           + '  row\n    button #settings "Settings" on=settings\n'
           + '    button "Close" on=quit\n')
    try:
        app = ui.load(doc)
    except Exception as e:
        # A refused class list: the defaults, once.
        if fallback:
            raise
        return _main(dict(_D), 'Settings refused (' + str(e) + '), defaults shown', True)
    tick = [0]

    def idle():
        tick[0] += 1
        if tick[0] % 40 == 0:
            app.set('state', _state(s)[:60])

    app.idle(idle)

    @app.on('settings')
    def _s(ev):
        raise _Go()
    try:
        app.run()
    except _Go:
        return True
    return False


def _sel(opts, v):
    return 'options=' + _q(opts) + ' value=' + _q(v if v in opts.split(',') else opts.split(',')[0])


def _onoff(s, k):
    return 'on' if s[k] == '1' else 'off'


def _settings(s):
    doc = ('window "' + _T + ' settings" accent=blue\n'
           + '  label "Layers (start the detector at the console)"\n  row\n'
           + '    toggle #det "Boxes" value=' + _onoff(s, 'det') + '\n'
           + '    toggle #seg "Mask" value=' + _onoff(s, 'seg') + '\n'
           + '    toggle #txt "Text" value=' + _onoff(s, 'txt') + '\n'
           + '  row\n    select #mask "Mask opacity" ' + _sel('0,0.2,0.4,0.6,0.8', s['mask']) + '\n'
           + '    select #text "Text panel" ' + _sel('top-left,top-right,bottom-center', s['text']) + '\n'
           + '    select #period "Caption every ms" ' + _sel('500,1000,2000,5000', s['period']) + '\n'
           + '  input #classes "Box classes name:#rgb:min" max=64 value=' + _q(s['classes']) + '\n'
           + '  input #segclasses "Mask classes name:#rgb" max=64 value=' + _q(s['segclasses']) + '\n'
           + '  row\n'
           + '    check #lbl_class "Label: class" value=' + _onoff(s, 'lbl_class') + '\n'
           + '    check #lbl_score "score" value=' + _onoff(s, 'lbl_score') + '\n'
           + '    check #lbl_age "age" value=' + _onoff(s, 'lbl_age') + '\n'
           + '  row\n    button #save "Save" accent=blue on=save\n    button "Back" on=quit\n')
    app = ui.load(doc)
    out = ['']

    @app.on('save')
    def _v(ev):
        for k in ('det', 'seg', 'txt', 'lbl_class', 'lbl_score', 'lbl_age'):
            s[k] = '1' if app.get(k) == 'on' else '0'
        for k in ('mask', 'text', 'classes', 'segclasses', 'period'):
            s[k] = (app.get(k) or _D[k]).replace('"', '')
        out[0] = _save(s)
        raise _Go()
    try:
        app.run()
    except _Go:
        pass
    return out[0]


_S = _load()
_N = ''
while _main(_S, _N):
    _N = _settings(_S)
    _S = _load() if _N.startswith('Saved') else _S

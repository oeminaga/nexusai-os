import ui

_MODELS = ['cube', 'pyramid', 'sphere', 'cylinder', 'cone', 'torus', 'bladder', 'colon']
_M = '{{model}}'.strip().lower()
if _M not in _MODELS:
    _M = 'cube'

# The view has focus first: arrow keys turn and tilt it, + and - zoom,
# SPACE starts or stops the spin, the mouse drags it.  TAB reaches the rest.
app = ui.load(r'''
window "{{title}}" accent=blue
  view3d #view h=400 spin=on
  row
    button #left "<" on=set:view:left
    button #right ">" on=set:view:right
    button #up "Up" on=set:view:up
    button #down "Down" on=set:view:down
    button #zin "+" on=set:view:in
    button #zout "-" on=set:view:out
  row
    select #model "Model" options="cube,pyramid,sphere,cylinder,cone,torus,bladder,colon" on=set:view:model={value}
    toggle #spin "Spin" value=on on=set:view:spin={value}
    toggle #wire "Wireframe" on=set:view:wire={value}
  row
    button "Reset" on=set:view:reset
    button "Close" on=quit
''')
# The buttons, the select and the toggles drive the view from the document
# (`on=set:view:...`, 2026-11-28): no Python handler per control.
app.set('model', _M)
app.set('view', 'model=' + _M)
app.run()

#!/usr/bin/env python3
"""
gen_headers.py <build_dir>
Generate *_src.h byte-array headers for all embedded Python modules.
Only writes if the content has changed (avoids spurious recompilation).
"""
import sys, os

BUILD = sys.argv[1]
os.makedirs(BUILD, exist_ok=True)

MODULES = [
    ('numpy.py',      'numpy_src'),
    ('pandas.py',     'pandas_src'),
    ('scipy.py',      'scipy_src'),
    ('sklearn.py',    'sklearn_src'),
    ('skimage.py',    'skimage_src'),
    ('lxml.py',       'lxml_src'),
    ('shapely.py',    'shapely_src'),
    ('tokenizers.py', 'tokenizers_src'),
    ('langchain.py',  'langchain_src'),
    ('botocore.py',   'botocore_src'),
    ('grpc.py',       'grpc_src'),
    ('ui.py',         'ui_src'),
    ('barcode.py',    'barcode_src'),
    ('pdf.py',        'pdf_src'),
    ('doc.py',        'doc_src'),
    ('sso.py',        'sso_src'),
    ('audio.py',      'audio_src'),
    ('voice.py',      'voice_src'),
    ('machine.py',    'machine_src'),
    ('elevenlabs.py', 'elevenlabs_src'),
    ('kubernetes.py', 'kubernetes_src'),
    ('requests.py',   'requests_src'),
    ('asyncio.py',    'asyncio_src'),
    ('socket.py',     'socket_src'),
    ('server.py',     'server_src'),
    ('camera.py',     'camera_src'),
    ('display.py',    'display_src'),
    ('cv2.py',        'cv2_src'),
    ('wlan.py',       'wlan_src'),
    ('os.py',         'os_src'),
    ('time.py',        'time_src'),
    ('utime.py',       'utime_src'),
    ('nn.py',         'nn_src'),
    ('pip.py',        'pip_src'),
    ('cloud.py',      'cloud_src'),
    ('fhir.py',       'fhir_py_src'),
    ('hl7.py',        'hl7_py_src'),
    ('mllp.py',       'mllp_py_src'),
    ('medchan.py',    'medchan_py_src'),
    ('records.py',    'records_py_src'),
    ('results.py',    'results_py_src'),
    ('app.py',        'app_py_src'),
    ('_appmains.py',  'appmains_py_src'),
    ('bluetooth.py',  'bluetooth_py_src'),
    ('ieee11073.py',  'ieee11073_py_src'),
    ('dicom.py',      'dicom_py_src'),
    ('medimage.py',   'medimage_py_src'),
    ('smart_auth.py', 'smart_auth_py_src'),
    ('demo_medical_protocols.py', 'demo_medical_protocols_src'),
    ('gui.py',        'gui_src'),
    ('gui_video_player.py', 'gui_video_player_src'),
    ('gui_demo.py', 'gui_demo_src'),
    ('text_echo.py', 'text_echo_src'),
    ('text_save.py', 'text_save_src'),
    ('demo_gui_customization.py', 'demo_gui_customization_src'),
    ('gui_illustration.py', 'gui_illustration_src'),
    ('demo_video_interactive.py', 'demo_video_interactive_src'),
    ('demo_native_rag.py', 'demo_native_rag_src'),
    ('gl.py',               'gl_src'),
    ('agent_os.py',          'agent_os_src'),
    ('nexusdoc.py',          'nexusdoc_src'),
    ('hashlib.py', 'hashlib_src'),
    ('base64.py', 'base64_src'),
    ('audit.py', 'audit_src'),
    ('webhook.py', 'webhook_src'),
    ('_mathx.py', '_mathx_src'),
    ('_randomx.py', '_randomx_src'),
    ('_collectionsx.py', '_collectionsx_src'),
]

for fname, var in MODULES:
    data  = open(fname, 'rb').read()
    chars = ','.join(str(b) for b in data)
    new   = (
        'static const char {}[] = {{{}}};\n'
        'static const unsigned int {}_len = sizeof({}) - 1;\n'
    ).format(var, chars + ',0', var, var)

    out = os.path.join(BUILD, var + '.h')
    try:
        existing = open(out).read()
    except OSError:
        existing = ''

    if new != existing:
        with open(out, 'w') as f:
            f.write(new)

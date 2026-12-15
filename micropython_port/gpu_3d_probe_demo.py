"""GPU 3D/OpenGL readiness demo for NexusAI OS Python runtime.

Run inside NexusAI OS Python shell:
  import os; exec(open('/tmp/gpu_3d_probe_demo.py').read())

(or upload this file to the guest filesystem and run it directly).
"""

import cv2


def print_status(title, status):
    print(title)
    print("  feature      :", status.get("feature"))
    print("  capsets      :", status.get("capsets"))
    print("  guest_submit :", status.get("guest_submit"))
    print("  virgl_capset :", status.get("virgl_capset"))
    print("  virgl_version:", status.get("virgl_version"))
    print("  virgl_size   :", status.get("virgl_size"))


before = cv2.gpu_3d_status()
print_status("Before probe", before)

ok = cv2.gpu_3d_probe()
print("Probe result  :", ok)

after = cv2.gpu_3d_status()
print_status("After probe", after)

if after.get("guest_submit"):
    print("OpenGL path status: READY (guest 3D submission available)")
else:
    print("OpenGL path status: NOT READY (feature/capset may exist, but submission failed)")

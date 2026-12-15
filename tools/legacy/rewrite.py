import os
import re

with open("micropython_port/gui.py") as f:
    gui_code = f.read()

# We need to add the theme colors natively and proper widgets?

"""Regression tests for GUI text history crossing the native input boundary."""

import sys

sys.path.insert(0, "micropython_port")

import text_echo
import text_save


for module in (text_echo, text_save):
    assert module._join_history_tail(["hello", b"world"], 2) == "world\nhello"
    assert module._join_history_tail(["old", "middle", b"new"], 2) == "new\nmiddle"

print("PASS: test_text_apps")

"""
Minimal pip compatibility layer for NexusAI OS MicroPython.

This supports local single-file installs and direct HTTPS module installs.
Packages are copied into /packages on-device so they remain importable
across sessions.
"""

import os
import _os

BUILTINS = (
    "agent_os",
    "asyncio",
    "botocore",
    "camera",
    "cloud",
    "cv2",
    "demo_native_rag",
    "demo_gui_customization",
    "elevenlabs",
    "gl",
    "grpc",
    "gui",
    "gui_video_player",
    "gui_illustration",
    "kubernetes",
    "langchain",
    "lxml",
    "nn",
    "numpy",
    "onnx",
    "os",
    "pandas",
    "pip",
    "requests",
    "scipy",
    "server",
    "shapely",
    "socket",
    "tokenizers",
    "wlan",
)

_install_dir_cache = None


def _basename(path):
    idx = path.rfind("/")
    if idx < 0:
        return path
    return path[idx + 1 :]


def _module_name(spec):
    name = _basename(spec)
    if name.endswith(".py"):
        name = name[:-3]
    if not name:
        raise ValueError("invalid module name")
    for ch in name:
        is_alnum = ("a" <= ch <= "z") or ("A" <= ch <= "Z") or ("0" <= ch <= "9")
        if not is_alnum and ch != "_":
            raise ValueError("module names must be ascii letters, digits, or underscore")
    return name


def _exists(path):
    try:
        os.stat(path)
        return True
    except:
        return False


def _ensure_dir(path):
    if _exists(path):
        return path
    try:
        os.mkdir(path)
        return path
    except:
        return None


def _install_dir():
    global _install_dir_cache
    if _install_dir_cache:
        return _install_dir_cache

    primary = _ensure_dir("/packages")
    if primary:
        _install_dir_cache = primary
        return primary

    fallback = _ensure_dir("./packages")
    if fallback:
        _install_dir_cache = fallback
        return fallback

    raise OSError("unable to create package directory")


def installed_path(name):
    module_name = _module_name(name)
    return _install_dir() + "/" + module_name + ".py"


def _copy_file(src, dst):
    if hasattr(os, "copy"):
        os.copy(src, dst)
        return

    with open(src, "rb") as src_file:
        payload = src_file.read()
    with open(dst, "wb") as dst_file:
        dst_file.write(payload)


def install(source, name=None):
    if source in BUILTINS and "/" not in source and not source.endswith(".py"):
        return {
            "name": source,
            "path": "embedded",
            "kind": "bundled",
        }

    if source.startswith("https://"):
        # 2026-09-29 (python-runtime-gui-v01): `_os` registers no `shell`
        # (nexusai_mp.c os_module_globals_table), so this branch used to die
        # with AttributeError. The console `pip install https://…` command
        # fetches over TLS inside the kernel; routing it through `_os.run`
        # would inherit that bridge's capability bypass
        # (python-runtime-gui-07), so fail loudly instead.
        raise NotImplementedError(
            "pip.install: HTTPS installs are console-only on this image; run "
            "'pip install {}' at the NexusAI console".format(source))

    module_name = _module_name(name or source)
    destination = installed_path(module_name)
    _copy_file(source, destination)
    return {
        "name": module_name,
        "path": destination,
        "kind": "installed",
    }


def uninstall(name):
    module_name = _module_name(name)
    if module_name in BUILTINS:
        raise ValueError("bundled modules cannot be removed")
    os.remove(installed_path(module_name))
    return True


def show(name):
    module_name = _module_name(name)
    if module_name in BUILTINS:
        return {
            "name": module_name,
            "path": "embedded",
            "kind": "bundled",
        }

    path = installed_path(module_name)
    stat = os.stat(path)
    return {
        "name": module_name,
        "path": path,
        "kind": "installed",
        "size": stat[6],
    }


def list():
    names = []
    for item in BUILTINS:
        names.append(item)

    try:
        for item in os.listdir(_install_dir()):
            if item.endswith(".py") and item != "__init__.py":
                names.append(item[:-3])
    except:
        pass

    names.sort()
    return names

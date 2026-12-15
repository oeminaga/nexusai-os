"""Host check of one app `main.py` for `checkApp` in app.js.

    python3 -I app_check.py <main.py> [<tools/nxui_check.py>]

Prints one problem per line and exits 1, or prints nothing and exits 0.
Syntax is checked with `ast`.  Every NXUI document held as a string literal
(`ui.load()` argument, any multi-line string starting with `window`, `*.nxui` files) is checked with the repository's `tools/nxui_check.py`, the
host mirror of the device parser; a document built at run time is not
checked here.  Nothing in the project directory is imported or executed.
"""

import ast
import importlib.util
import os
import sys


def folded(node):
    """The text of a string literal or of `+` joined literals, else None."""
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return node.value
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        left, right = folded(node.left), folded(node.right)
        if left is not None and right is not None:
            return left + right
    return None


def documents(tree, directory):
    """(file, line, text) of every NXUI document the app holds as a literal: the
    first argument of `ui.load`, any string that starts with `window`, and
    each `*.nxui` file beside main.py (line 1)."""
    seen = set()
    for node in ast.walk(tree):
        text = None
        if (
            isinstance(node, ast.Call)
            and isinstance(node.func, ast.Attribute)
            and node.func.attr == "load"
            and isinstance(node.func.value, ast.Name)
            and node.func.value.id == "ui"
            and node.args
        ):
            node, text = node.args[0], folded(node.args[0])
        elif isinstance(node, (ast.Constant, ast.BinOp)):
            text = folded(node)
            if text is not None and not (text.lstrip().startswith("window") and "\n" in text):
                text = None
        if text is not None and (node.lineno, text) not in seen:
            seen.add((node.lineno, text))
            yield "main.py", node.lineno, text
    try:
        names = sorted(n for n in os.listdir(directory) if n.endswith(".nxui"))
    except OSError:
        names = []
    for name in names:
        with open(os.path.join(directory, name), encoding="utf-8") as stream:
            yield name, 1, stream.read()


def main(argv):
    path = argv[1]
    with open(path, encoding="utf-8") as stream:
        source = stream.read()
    try:
        tree = ast.parse(source, path)
    except SyntaxError as error:
        print(f"main.py:{error.lineno}: {error.msg}")
        return 1
    checker = None
    if len(argv) > 2:
        spec = importlib.util.spec_from_file_location("nxui_check", argv[2])
        checker = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(checker)
    failed = False
    if checker:
        for label, line_no, document in documents(tree, os.path.dirname(os.path.abspath(path))):
            found = checker.check(document)
            if found:
                line, code, detail = found
                # A document that opens with a newline starts one line below
                # the literal's own line, which is what `lineno` names.
                where = line_no + line - 1
                print(f"{label}:{where}: NXUI {code}" + (f": {detail}" if detail else ""))
                failed = True
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))

#!/usr/bin/env python3
"""Desktop wizard for NexusAI OS board media preparation.

The GUI is intentionally a front end for scripts/prepare_board_media.sh.  The
shell script remains the source of truth for real formatting, build, sync, and
manifest behavior; this wrapper focuses on safer selection and command preview.
"""

from __future__ import annotations

import argparse
import os
import shlex
import subprocess
import sys
import threading
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable


SOURCE_SCRIPT_DIR = Path(__file__).resolve().parent


def find_repo_root(explicit: str = "") -> Path:
    candidates: list[Path] = []
    if explicit:
        candidates.append(Path(explicit))
    env_root = os.environ.get("NEXUSAI_MEDIA_REPO")
    if env_root:
        candidates.append(Path(env_root))
    candidates.append(Path.cwd())

    if getattr(sys, "frozen", False):
        exe_path = Path(sys.executable).resolve()
        candidates.extend([exe_path.parent, *exe_path.parents])

    candidates.extend([SOURCE_SCRIPT_DIR.parent, SOURCE_SCRIPT_DIR, *SOURCE_SCRIPT_DIR.parents])

    for candidate in candidates:
        root = candidate.resolve()
        if (root / "scripts" / "prepare_board_media.sh").is_file():
            return root
        if (root / "prepare_board_media.sh").is_file():
            return root.parent

    return candidates[0].resolve() if candidates else Path.cwd().resolve()


def media_script_path(repo_root: str = "") -> Path:
    return find_repo_root(repo_root) / "scripts" / "prepare_board_media.sh"

BOARD_CHOICES = (
    ("orangepi-ai-station", "Orange Pi AI Station", "RK3588S U-Boot payload"),
    ("orangepi-5-ultra", "Orange Pi 5 Ultra", "RK3588 U-Boot payload"),
    ("arduino-ventuno-q", "Arduino Ventuno Q", "Edge U-Boot payload"),
    ("ti-am62x", "TI AM62x", "Edge U-Boot payload + TIDL profile"),
    ("raspberry-pi", "Raspberry Pi", "Firmware boot partition payload"),
    ("orange-pi", "Orange Pi group", "Package both Orange Pi bundles"),
    ("edge", "Edge group", "Package Ventuno Q and TI AM62x bundles"),
    ("all", "All supported boards", "Package every board bundle"),
)

BOARD_LABELS = {key: label for key, label, _ in BOARD_CHOICES}


@dataclass
class MediaConfig:
    board: str = "orangepi-5-ultra"
    destination: str = "mounted"  # mounted, device, package
    mount_point: str = ""
    device: str = ""
    output_root: str = ".state/board-images"
    staging_dir: str = ""
    image_size: str = "64m"
    rk3588_load_addr: str = "0x00480000"
    generic_load_addr: str = "0x40080000"
    rpi_firmware_dir: str = ""
    manifest_dir: str = ".state/flash-manifests"
    volume_label: str = ""
    mount_dir: str = ""
    repo_root: str = ""
    yes: bool = False
    skip_build: bool = False
    verify_only: bool = False
    dry_run: bool = False
    eject: bool = False
    non_interactive: bool = True


def shell_join(argv: Iterable[str]) -> str:
    return shlex.join(list(argv))


def build_command(config: MediaConfig) -> list[str]:
    cmd = ["bash", str(media_script_path(config.repo_root)), "--board", config.board]

    if config.destination == "package":
        cmd.append("--package-only")
    elif config.destination == "mounted":
        if not config.mount_point:
            raise ValueError("mounted destination requires a mount point")
        cmd.extend(["--mount-point", config.mount_point])
    elif config.destination == "device":
        if not config.device:
            raise ValueError("device destination requires a device path")
        cmd.extend(["--device", config.device, "--format"])
        if config.yes:
            cmd.append("--yes")
    else:
        raise ValueError(f"unknown destination: {config.destination}")

    option_pairs = (
        ("--output-root", config.output_root),
        ("--staging-dir", config.staging_dir),
        ("--image-size", config.image_size),
        ("--rk3588-load-addr", config.rk3588_load_addr),
        ("--generic-load-addr", config.generic_load_addr),
        ("--rpi-firmware-dir", config.rpi_firmware_dir),
        ("--manifest-dir", config.manifest_dir),
        ("--volume-label", config.volume_label),
        ("--mount-dir", config.mount_dir),
    )
    for flag, value in option_pairs:
        if value:
            cmd.extend([flag, value])

    if config.skip_build:
        cmd.append("--skip-build")
    if config.verify_only:
        cmd.append("--verify-only")
    if config.dry_run:
        cmd.append("--dry-run")
    if config.eject:
        cmd.append("--eject")
    if config.non_interactive:
        cmd.append("--non-interactive")

    return cmd


def plan_summary(config: MediaConfig) -> str:
    label = BOARD_LABELS.get(config.board, config.board)
    lines = [
        "Plan summary",
        f"- Board: {label}",
        f"- Destination: {config.destination}",
        f"- Output root: {config.output_root}",
        f"- Manifest dir: {config.manifest_dir}",
        f"- Image size: {config.image_size}",
    ]
    if config.destination == "mounted":
        lines.append(f"- Target mount: {config.mount_point or '(not selected)'}")
    elif config.destination == "device":
        lines.append(f"- Target device: {config.device or '(not selected)'}")
        lines.append("- Format: yes - DESTROYS DATA on the selected device")
        lines.append(f"- Destructive confirmation: {'yes' if config.yes else 'not confirmed'}")
    else:
        lines.append("- Copy: package only, no media writes")
    if config.rpi_firmware_dir:
        lines.append(f"- Raspberry Pi firmware: {config.rpi_firmware_dir}")
    if config.staging_dir:
        lines.append(f"- Exact staging dir: {config.staging_dir}")
    if config.skip_build:
        lines.append("- Build: skipped")
    else:
        lines.append("- Build: enabled")
    if config.verify_only:
        lines.append("- Copy: verify-only")
    if config.dry_run:
        lines.append("- Dry run: yes")
    if config.eject:
        lines.append("- Finalization: eject/unmount after copy")
    else:
        lines.append("- Finalization: leave mounted")
    if config.board == "raspberry-pi":
        lines.append("- Note: Raspberry Pi needs firmware files for a complete boot card.")
    elif config.board in {"orangepi-ai-station", "orangepi-5-ultra"}:
        lines.append("- Note: Rockchip boot firmware is not provisioned by this tool.")
    elif config.board in {"arduino-ventuno-q", "ti-am62x"}:
        lines.append("- Note: Vendor boot firmware is not provisioned by this tool.")
    else:
        lines.append("- Note: Board groups are package-only unless one board is selected.")
    return "\n".join(lines)


def config_from_args(args: argparse.Namespace) -> MediaConfig:
    return MediaConfig(
        board=args.board,
        destination=args.destination,
        mount_point=args.mount_point or "",
        device=args.device or "",
        output_root=args.output_root,
        staging_dir=args.staging_dir or "",
        image_size=args.image_size,
        rk3588_load_addr=args.rk3588_load_addr,
        generic_load_addr=args.generic_load_addr,
        rpi_firmware_dir=args.rpi_firmware_dir or "",
        manifest_dir=args.manifest_dir,
        volume_label=args.volume_label or "",
        mount_dir=args.mount_dir or "",
        repo_root=args.repo_root or "",
        yes=args.yes,
        skip_build=args.skip_build,
        verify_only=args.verify_only,
        dry_run=args.dry_run,
        eject=args.eject,
    )


def run_self_test() -> int:
    mounted = MediaConfig(
        board="ti-am62x",
        destination="mounted",
        mount_point="/tmp/nexusai-test-mount",
        skip_build=True,
        dry_run=True,
    )
    mounted_cmd = build_command(mounted)
    assert "--board" in mounted_cmd and "ti-am62x" in mounted_cmd
    assert "--mount-point" in mounted_cmd and "/tmp/nexusai-test-mount" in mounted_cmd
    assert "--skip-build" in mounted_cmd and "--dry-run" in mounted_cmd

    package = MediaConfig(board="edge", destination="package")
    package_cmd = build_command(package)
    assert "--package-only" in package_cmd

    device = MediaConfig(
        board="raspberry-pi",
        destination="device",
        device="/dev/fake-sd-card",
        rpi_firmware_dir="/tmp/rpi-fw",
        yes=True,
    )
    device_cmd = build_command(device)
    assert "--device" in device_cmd and "/dev/fake-sd-card" in device_cmd
    assert "--format" in device_cmd and "--yes" in device_cmd
    assert "--rpi-firmware-dir" in device_cmd and "/tmp/rpi-fw" in device_cmd
    assert "DESTROYS DATA" in plan_summary(device)

    print("gui self-test: PASS")
    return 0


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Launch or test the NexusAI OS board media desktop wizard.",
    )
    parser.add_argument("--print-command", action="store_true", help="Print the generated CLI command and exit.")
    parser.add_argument("--self-test", action="store_true", help="Run headless command-builder tests and exit.")
    parser.add_argument("--board", default="orangepi-5-ultra", choices=[b[0] for b in BOARD_CHOICES])
    parser.add_argument("--destination", default="mounted", choices=("mounted", "device", "package"))
    parser.add_argument("--mount-point")
    parser.add_argument("--device")
    parser.add_argument("--output-root", default=".state/board-images")
    parser.add_argument("--staging-dir")
    parser.add_argument("--image-size", default="64m")
    parser.add_argument("--rk3588-load-addr", default="0x00480000")
    parser.add_argument("--generic-load-addr", default="0x40080000")
    parser.add_argument("--rpi-firmware-dir")
    parser.add_argument("--manifest-dir", default=".state/flash-manifests")
    parser.add_argument("--volume-label")
    parser.add_argument("--mount-dir")
    parser.add_argument("--repo-root", help="Path to the NexusAI OS checkout used by generated commands.")
    parser.add_argument("--yes", action="store_true")
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument("--verify-only", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--eject", action="store_true")
    return parser.parse_args(argv)


class WizardApp:
    def __init__(self, root, initial: MediaConfig) -> None:
        import tkinter as tk
        from tkinter import ttk

        self.tk = tk
        self.ttk = ttk
        self.root = root
        self.root.title("NexusAI OS Board Media Wizard")
        self.root.geometry("1080x760")
        self.root.minsize(960, 680)
        self.step = 0

        self.board = tk.StringVar(value=initial.board)
        self.destination = tk.StringVar(value=initial.destination)
        self.mount_point = tk.StringVar(value=initial.mount_point)
        self.device = tk.StringVar(value=initial.device)
        self.output_root = tk.StringVar(value=initial.output_root)
        self.staging_dir = tk.StringVar(value=initial.staging_dir)
        self.image_size = tk.StringVar(value=initial.image_size)
        self.rk3588_load_addr = tk.StringVar(value=initial.rk3588_load_addr)
        self.generic_load_addr = tk.StringVar(value=initial.generic_load_addr)
        self.rpi_firmware_dir = tk.StringVar(value=initial.rpi_firmware_dir)
        self.manifest_dir = tk.StringVar(value=initial.manifest_dir)
        self.volume_label = tk.StringVar(value=initial.volume_label)
        self.mount_dir = tk.StringVar(value=initial.mount_dir)
        self.repo_root = tk.StringVar(value=initial.repo_root or str(find_repo_root()))
        self.confirm_erase = tk.BooleanVar(value=initial.yes)
        self.skip_build = tk.BooleanVar(value=initial.skip_build)
        self.verify_only = tk.BooleanVar(value=initial.verify_only)
        self.dry_run = tk.BooleanVar(value=initial.dry_run)
        self.eject = tk.BooleanVar(value=initial.eject)

        self.root.columnconfigure(1, weight=1)
        self.root.rowconfigure(0, weight=1)

        self.sidebar = ttk.Frame(root, padding=(18, 20))
        self.sidebar.grid(row=0, column=0, sticky="ns")
        self.content = ttk.Frame(root, padding=(24, 22))
        self.content.grid(row=0, column=1, sticky="nsew")
        self.content.columnconfigure(0, weight=1)
        self.content.rowconfigure(1, weight=1)
        self.footer = ttk.Frame(root, padding=(24, 10))
        self.footer.grid(row=1, column=0, columnspan=2, sticky="ew")
        self.footer.columnconfigure(1, weight=1)

        self.step_labels = []
        for index, label in enumerate(("Board", "Destination", "Options", "Review", "Run")):
            item = ttk.Label(self.sidebar, text=f"{index + 1}. {label}", padding=(0, 8))
            item.grid(row=index, column=0, sticky="w")
            self.step_labels.append(item)

        self.back_button = ttk.Button(self.footer, text="Back", command=self.back)
        self.back_button.grid(row=0, column=0, padx=(0, 8))
        self.next_button = ttk.Button(self.footer, text="Next", command=self.next)
        self.next_button.grid(row=0, column=2, padx=(8, 0))
        self.close_button = ttk.Button(self.footer, text="Close", command=self.root.destroy)
        self.close_button.grid(row=0, column=3, padx=(8, 0))

        self.render()

    def config(self) -> MediaConfig:
        return MediaConfig(
            board=self.board.get(),
            destination=self.destination.get(),
            mount_point=self.mount_point.get().strip(),
            device=self.device.get().strip(),
            output_root=self.output_root.get().strip() or ".state/board-images",
            staging_dir=self.staging_dir.get().strip(),
            image_size=self.image_size.get().strip() or "64m",
            rk3588_load_addr=self.rk3588_load_addr.get().strip() or "0x00480000",
            generic_load_addr=self.generic_load_addr.get().strip() or "0x40080000",
            rpi_firmware_dir=self.rpi_firmware_dir.get().strip(),
            manifest_dir=self.manifest_dir.get().strip() or ".state/flash-manifests",
            volume_label=self.volume_label.get().strip(),
            mount_dir=self.mount_dir.get().strip(),
            repo_root=self.repo_root.get().strip(),
            yes=self.confirm_erase.get(),
            skip_build=self.skip_build.get(),
            verify_only=self.verify_only.get(),
            dry_run=self.dry_run.get(),
            eject=self.eject.get(),
        )

    def clear_content(self) -> None:
        for child in self.content.winfo_children():
            child.destroy()
        for index, label in enumerate(self.step_labels):
            label.configure(text=f"{index + 1}. {('Board', 'Destination', 'Options', 'Review', 'Run')[index]}")
        self.step_labels[self.step].configure(text=f"> {self.step + 1}. {('Board', 'Destination', 'Options', 'Review', 'Run')[self.step]}")

    def title(self, text: str, detail: str) -> None:
        header = self.ttk.Label(self.content, text=text, font=("TkDefaultFont", 18, "bold"))
        header.grid(row=0, column=0, sticky="w")
        sub = self.ttk.Label(self.content, text=detail, wraplength=760)
        sub.grid(row=1, column=0, sticky="new", pady=(6, 14))

    def render(self) -> None:
        self.clear_content()
        if self.step == 0:
            self.render_board()
        elif self.step == 1:
            self.render_destination()
        elif self.step == 2:
            self.render_options()
        elif self.step == 3:
            self.render_review()
        else:
            self.render_run()
        self.back_button.configure(state="normal" if self.step > 0 else "disabled")
        self.next_button.configure(text="Run" if self.step == 4 else "Next")

    def render_board(self) -> None:
        self.title("Choose The Board", "Select one board for SD-card preparation, or a group for package-only builds.")
        frame = self.ttk.Frame(self.content)
        frame.grid(row=2, column=0, sticky="nsew")
        for index, (key, label, detail) in enumerate(BOARD_CHOICES):
            item = self.ttk.Radiobutton(frame, text=f"{label}  -  {detail}", value=key, variable=self.board)
            item.grid(row=index, column=0, sticky="w", pady=5)

    def browse_directory(self, variable) -> None:
        from tkinter import filedialog

        selected = filedialog.askdirectory()
        if selected:
            variable.set(selected)

    def render_destination(self) -> None:
        self.title("Choose Destination", "Mounted-volume mode is safest. Device-format mode erases the selected disk.")
        frame = self.ttk.Frame(self.content)
        frame.grid(row=2, column=0, sticky="nsew")
        modes = (
            ("mounted", "Mounted FAT partition or boot volume", "Copies files only. No formatting."),
            ("device", "Whole SD card device", "Erases and formats the selected device. DESTROYS DATA."),
            ("package", "Package only", "Builds bundles without copying to media."),
        )
        for index, (key, label, detail) in enumerate(modes):
            self.ttk.Radiobutton(frame, text=f"{label}  -  {detail}", value=key, variable=self.destination).grid(
                row=index, column=0, columnspan=3, sticky="w", pady=5
            )

        self.entry_row(frame, 4, "Mounted path", self.mount_point, browse=True)
        self.entry_row(frame, 5, "Device path", self.device)
        self.ttk.Button(frame, text="List Devices", command=self.show_devices).grid(row=5, column=3, sticky="w", padx=(8, 0))
        self.ttk.Checkbutton(frame, text="I understand device formatting destroys data", variable=self.confirm_erase).grid(
            row=6, column=1, columnspan=3, sticky="w", pady=(10, 0)
        )

    def entry_row(self, parent, row: int, label: str, variable, browse: bool = False) -> None:
        self.ttk.Label(parent, text=label).grid(row=row, column=0, sticky="w", pady=6)
        entry = self.ttk.Entry(parent, textvariable=variable, width=62)
        entry.grid(row=row, column=1, columnspan=2, sticky="ew", pady=6)
        parent.columnconfigure(2, weight=1)
        if browse:
            self.ttk.Button(parent, text="Browse", command=lambda: self.browse_directory(variable)).grid(
                row=row, column=3, sticky="w", padx=(8, 0)
            )

    def show_devices(self) -> None:
        from tkinter import messagebox

        host = sys.platform
        if host == "darwin":
            cmd = ["diskutil", "list", "external", "physical"]
        else:
            cmd = ["lsblk", "-o", "NAME,SIZE,TYPE,TRAN,MODEL,MOUNTPOINTS"]
        try:
            output = subprocess.check_output(cmd, text=True, stderr=subprocess.STDOUT)
        except Exception as exc:  # pragma: no cover - GUI-only path
            output = f"Could not list devices with {shell_join(cmd)}\n\n{exc}"
        messagebox.showinfo("Candidate Devices", output[:5000])

    def render_options(self) -> None:
        self.title("Options", "Defaults are tuned for the current board support. Change only what your board requires.")
        frame = self.ttk.Frame(self.content)
        frame.grid(row=2, column=0, sticky="nsew")
        rows = (
            ("Output root", self.output_root, True),
            ("Exact staging dir", self.staging_dir, True),
            ("Image size", self.image_size, False),
            ("RK3588 load address", self.rk3588_load_addr, False),
            ("Generic load address", self.generic_load_addr, False),
            ("Raspberry Pi firmware", self.rpi_firmware_dir, True),
            ("Manifest dir", self.manifest_dir, True),
            ("Volume label", self.volume_label, False),
            ("Linux mount dir", self.mount_dir, True),
            ("Repo root", self.repo_root, True),
        )
        for row, (label, variable, browse) in enumerate(rows):
            self.entry_row(frame, row, label, variable, browse=browse)
        checks = self.ttk.Frame(frame)
        checks.grid(row=len(rows), column=0, columnspan=4, sticky="w", pady=(12, 0))
        self.ttk.Checkbutton(checks, text="Skip build", variable=self.skip_build).grid(row=0, column=0, sticky="w", padx=(0, 18))
        self.ttk.Checkbutton(checks, text="Verify only", variable=self.verify_only).grid(row=0, column=1, sticky="w", padx=(0, 18))
        self.ttk.Checkbutton(checks, text="Dry run", variable=self.dry_run).grid(row=0, column=2, sticky="w", padx=(0, 18))
        self.ttk.Checkbutton(checks, text="Eject after copy", variable=self.eject).grid(row=0, column=3, sticky="w")

    def render_review(self) -> None:
        self.title("Review Plan", "Check the generated command before running. Dry run is useful for first attempts.")
        frame = self.ttk.Frame(self.content)
        frame.grid(row=2, column=0, sticky="nsew")
        frame.columnconfigure(0, weight=1)
        frame.rowconfigure(1, weight=1)
        config = self.config()
        self.ttk.Label(frame, text="Plan").grid(row=0, column=0, sticky="w")
        plan = self.tk.Text(frame, height=13, wrap="word")
        plan.grid(row=1, column=0, sticky="nsew", pady=(4, 12))
        plan.insert("1.0", plan_summary(config))
        plan.configure(state="disabled")
        self.ttk.Label(frame, text="Command").grid(row=2, column=0, sticky="w")
        command = self.tk.Text(frame, height=5, wrap="word")
        command.grid(row=3, column=0, sticky="ew", pady=(4, 0))
        try:
            command.insert("1.0", shell_join(build_command(config)))
        except ValueError as exc:
            command.insert("1.0", f"Cannot build command: {exc}")
        command.configure(state="disabled")

    def render_run(self) -> None:
        self.title("Run", "The command output appears here. Keep this window open until the process exits.")
        frame = self.ttk.Frame(self.content)
        frame.grid(row=2, column=0, sticky="nsew")
        frame.columnconfigure(0, weight=1)
        frame.rowconfigure(1, weight=1)
        self.run_button = self.ttk.Button(frame, text="Start", command=self.start_run)
        self.run_button.grid(row=0, column=0, sticky="w", pady=(0, 8))
        self.output = self.tk.Text(frame, height=24, wrap="word")
        self.output.grid(row=1, column=0, sticky="nsew")

    def validate_current(self) -> bool:
        from tkinter import messagebox

        config = self.config()
        try:
            build_command(config)
        except ValueError as exc:
            if self.step in (1, 3, 4):
                messagebox.showerror("Missing Selection", str(exc))
                return False
        if self.step >= 1 and config.destination == "device" and not config.yes:
            messagebox.showerror("Confirmation Required", "Device formatting destroys data. Check the confirmation box first.")
            return False
        return True

    def next(self) -> None:
        if self.step == 4:
            self.start_run()
            return
        if not self.validate_current():
            return
        self.step += 1
        self.render()

    def back(self) -> None:
        if self.step > 0:
            self.step -= 1
            self.render()

    def append_output(self, text: str) -> None:
        self.output.insert("end", text)
        self.output.see("end")

    def start_run(self) -> None:
        config = self.config()
        if config.destination == "device" and not config.yes:
            self.validate_current()
            return
        try:
            cmd = build_command(config)
        except ValueError as exc:
            self.append_output(f"Cannot run: {exc}\n")
            return
        self.run_button.configure(state="disabled")
        self.append_output(f"+ {shell_join(cmd)}\n\n")

        def worker() -> None:
            proc = subprocess.Popen(
                cmd,
                cwd=str(find_repo_root(config.repo_root)),
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                bufsize=1,
            )
            assert proc.stdout is not None
            for line in proc.stdout:
                self.root.after(0, self.append_output, line)
            rc = proc.wait()
            self.root.after(0, self.append_output, f"\nProcess exited with code {rc}\n")
            self.root.after(0, self.run_button.configure, {"state": "normal"})

        threading.Thread(target=worker, daemon=True).start()


def launch_gui(config: MediaConfig) -> int:
    try:
        import tkinter as tk
    except Exception as exc:
        print(f"prepare_board_media_gui: Tkinter is not available: {exc}", file=sys.stderr)
        return 2
    root = tk.Tk()
    WizardApp(root, config)
    root.mainloop()
    return 0


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    if args.self_test:
        return run_self_test()
    config = config_from_args(args)
    if args.print_command:
        print(shell_join(build_command(config)))
        return 0
    return launch_gui(config)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))

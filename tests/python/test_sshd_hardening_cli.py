"""
Regression checks for SSH hardening CLI/daemon surfaces.

This validates that security-critical command paths and status fields
remain present after refactors.
"""

from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SSHD_RS = ROOT / "src" / "kernel" / "sshd.rs"
CLI_RS = ROOT / "src" / "kernel" / "cli.rs"
SSHD_THROTTLE_RS = ROOT / "src" / "kernel" / "sshd_throttle.rs"
MAIN_RS = ROOT / "src" / "main.rs"
SSH_RS = ROOT / "src" / "kernel" / "ssh.rs"
SECURITY_RS = ROOT / "src" / "kernel" / "security.rs"
NET_RS = ROOT / "src" / "kernel" / "net.rs"
README = ROOT / "docs" / "REFERENCE.md"


def _read(path: Path) -> str:
    data = path.read_text(encoding="utf-8")
    assert data, f"empty file: {path}"
    return data


def assert_contains(haystack: str, needle: str, name: str) -> None:
    assert needle in haystack, f"missing {name}: {needle}"


def main() -> None:
    sshd_src = _read(SSHD_RS)
    cli_src = _read(CLI_RS)
    throttle_src = _read(SSHD_THROTTLE_RS)
    main_src = _read(MAIN_RS)
    ssh_src = _read(SSH_RS)
    security_src = _read(SECURITY_RS)
    net_src = _read(NET_RS)
    readme = _read(README)

    # Daemon API/status surface
    assert_contains(sshd_src, "pub throttled_ips: usize", "sshd status throttled field")
    assert_contains(sshd_src, "pub listening: bool", "sshd status listener field")
    assert_contains(sshd_src, "configured_port: u16", "sshd configured port")
    assert_contains(sshd_src, "fn refresh_listen_state", "sshd listener policy gate")
    assert_contains(throttle_src, "pub struct AuthThrottleSnapshot", "throttle snapshot struct")
    assert_contains(sshd_src, "pub use crate::kernel::sshd_throttle::AuthThrottleSnapshot", "sshd re-exports snapshot")
    assert_contains(sshd_src, "pub const AUTH_THROTTLE_SNAPSHOT_CAP", "throttle snapshot cap")
    assert_contains(sshd_src, "pub fn clear_auth_throttle()", "throttle clear API")
    assert_contains(sshd_src, "pub fn list_auth_throttle(", "throttle list API")

    # CLI operator controls/status output
    assert_contains(cli_src, "listening=", "sshd status listening field")
    assert_contains(cli_src, "throttled-ips=", "sshd status output throttled field")
    assert_contains(
        cli_src,
        "sshd: usage: sshd throttle [status|list|clear]",
        "sshd throttle usage string",
    )
    assert_contains(
        cli_src,
        "sshd: commands: start, stop, status, password <pw|off>, port <n>, throttle [status|list|clear]",
        "sshd command summary",
    )

    # Operator documentation
    assert_contains(readme, "sshd throttle status", "README throttle status docs")
    assert_contains(readme, "sshd throttle clear", "README throttle clear docs")

    # Secure discovery defaults
    assert "kernel::sshd::set_password(b\"nexusai\")" not in main_src
    assert_contains(ssh_src, "require_key: true", "SSH strict-key default")
    assert_contains(security_src, "fn material_nonzero(", "trusted key zero-material guard")
    assert "send_arp_reply(net, [0xff" not in net_src

    print("PASS: test_sshd_hardening_cli")


if __name__ == "__main__":
    main()

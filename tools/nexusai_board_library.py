#!/usr/bin/env python3
"""Board/manufacturer catalog for NexusAI Imager.

This is the first pass at a manufacturer library: structured board metadata
that the GUI can use to auto-pick a known-good image and show board-specific
notes before flashing.
"""

from __future__ import annotations

from dataclasses import dataclass
import pathlib
from typing import Iterable

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
BOARD_IMAGE_ROOT = REPO_ROOT / ".state" / "board-images"

# Keep Orange Pi logo local to avoid intermittent upstream CDN failures.
ORANGE_PI_VENDOR_LOGO_DATA_URI = (
    "data:image/svg+xml;utf8,"
    "%3Csvg%20xmlns%3D%27http%3A//www.w3.org/2000/svg%27%20viewBox%3D%270%200%20320%20160%27%3E"
    "%3Cdefs%3E%3ClinearGradient%20id%3D%27g%27%20x1%3D%270%27%20y1%3D%270%27%20x2%3D%271%27%20y2%3D%271%27%3E"
    "%3Cstop%20offset%3D%270%25%27%20stop-color%3D%27%23f97316%27/%3E"
    "%3Cstop%20offset%3D%27100%25%27%20stop-color%3D%27%23ea580c%27/%3E"
    "%3C/linearGradient%3E%3C/defs%3E"
    "%3Crect%20width%3D%27320%27%20height%3D%27160%27%20rx%3D%2722%27%20fill%3D%27url%28%23g%29%27/%3E"
    "%3Ctext%20x%3D%27160%27%20y%3D%2794%27%20text-anchor%3D%27middle%27%20font-family%3D%27Segoe%20UI%2CArial%2Csans-serif%27%20font-size%3D%2748%27%20fill%3D%27white%27%3EOrange%20Pi%3C/text%3E"
    "%3C/svg%3E"
)


@dataclass(frozen=True)
class BoardProfile:
    manufacturer: str
    slug: str
    display_name: str
    default_image: str
    notes: str
    release_channel: str = "stable"
    package_url: str | None = None
    checksum_url: str | None = None
    board_photo_url: str | None = None
    vendor_logo_url: str | None = None
    aliases: tuple[str, ...] = ()

    def resolved_image(self) -> pathlib.Path:
        return (REPO_ROOT / self.default_image).resolve()


BOARD_PROFILES: tuple[BoardProfile, ...] = (
    BoardProfile(
        manufacturer="Orange Pi",
        slug="orangepi-5b",
        display_name="Orange Pi 5B",
        default_image=".state/board-images/orangepi-5b/disk.img",
        notes="RK3588S board. Use the 5B DTB and split-loader or source-built U-Boot artifacts.",
        release_channel="edge",
        package_url=None,
        checksum_url=None,
        board_photo_url=None,
        vendor_logo_url=ORANGE_PI_VENDOR_LOGO_DATA_URI,
        aliases=("opi5b", "orangepi5b", "orange-pi-5b"),
    ),
    BoardProfile(
        manufacturer="Orange Pi",
        slug="orangepi-5-plus",
        display_name="Orange Pi 5 Plus",
        default_image=".state/board-images/orangepi-5-plus/disk.img",
        notes="RK3588 board. Use the Plus-specific bootloader/DTB path and SPI flow when needed.",
        release_channel="current",
        package_url=None,
        checksum_url=None,
        board_photo_url=None,
        vendor_logo_url=ORANGE_PI_VENDOR_LOGO_DATA_URI,
        aliases=("opi5plus", "orangepi5plus", "orange-pi-5-plus"),
    ),
    BoardProfile(
        manufacturer="Orange Pi",
        slug="orangepi-ai-station",
        display_name="Orange Pi AI Station",
        default_image=".state/board-images/orangepi-ai-station/disk.img",
        notes="RK3588S board. Payload image plus Rockchip bootloader artifacts when creating a blank SD.",
        release_channel="current",
        package_url=None,
        checksum_url=None,
        board_photo_url=None,
        vendor_logo_url=ORANGE_PI_VENDOR_LOGO_DATA_URI,
        aliases=("ai-station", "orangepi-ai", "orange-pi-ai-station"),
    ),
    BoardProfile(
        manufacturer="Orange Pi",
        slug="orangepi-5-ultra",
        display_name="Orange Pi 5 Ultra",
        default_image=".state/board-images/orangepi-5-ultra/disk.img",
        notes="RK3588 board. Use the 5 Ultra bootloader and DTB profile.",
        release_channel="current",
        package_url=None,
        checksum_url=None,
        board_photo_url=None,
        vendor_logo_url=ORANGE_PI_VENDOR_LOGO_DATA_URI,
        aliases=("opi5ultra", "orangepi5ultra", "orange-pi-5-ultra"),
    ),
    BoardProfile(
        manufacturer="Raspberry Pi",
        slug="raspberry-pi",
        display_name="Raspberry Pi 4/5",
        default_image=".state/board-images/raspberry-pi/disk.img",
        notes="Legacy Raspberry Pi path; firmware handling differs from Rockchip boards.",
        release_channel="stable",
        package_url=None,
        checksum_url=None,
        board_photo_url="https://www.raspberrypi.com/app/uploads/2022/02/Raspberry-Pi-4-Model-B-2.jpg",
        vendor_logo_url="https://www.raspberrypi.com/app/uploads/2021/12/cropped-RPi-Logo-Reg-SCREEN-630x630.png",
        aliases=("rpi", "raspi", "raspberry-pi-4", "raspberry-pi-5"),
    ),
)


MANUFACTURERS: tuple[str, ...] = tuple(dict.fromkeys(profile.manufacturer for profile in BOARD_PROFILES))


def board_profiles_for(manufacturer: str) -> list[BoardProfile]:
    return [profile for profile in BOARD_PROFILES if profile.manufacturer == manufacturer]


def _resolve_alias(value: str) -> str:
    normalized = value.strip().lower()
    for profile in BOARD_PROFILES:
        if normalized == profile.slug:
            return profile.slug
        if normalized == profile.display_name.lower():
            return profile.slug
        if normalized in profile.aliases:
            return profile.slug
    return normalized


def get_board_profile(identifier: str) -> BoardProfile | None:
    slug = _resolve_alias(identifier)
    for profile in BOARD_PROFILES:
        if profile.slug == slug:
            return profile
    return None


def default_profile_for_manufacturer(manufacturer: str) -> BoardProfile | None:
    profiles = board_profiles_for(manufacturer)
    return profiles[0] if profiles else None


def profile_choices(manufacturer: str) -> list[str]:
    return [profile.display_name for profile in board_profiles_for(manufacturer)]


def profile_for_display(display_name: str) -> BoardProfile | None:
    for profile in BOARD_PROFILES:
        if profile.display_name == display_name:
            return profile
    return None


def board_photo_path(profile: BoardProfile) -> pathlib.Path:
    return REPO_ROOT / "assets" / "boards" / f"{profile.slug}.png"


def vendor_logo_path(profile: BoardProfile) -> pathlib.Path:
    return REPO_ROOT / "assets" / "vendors" / f"{profile.manufacturer.lower().replace(' ', '-')}.png"


def discover_available_default_images() -> list[pathlib.Path]:
    if not BOARD_IMAGE_ROOT.exists():
        return []
    return sorted(p.resolve() for p in BOARD_IMAGE_ROOT.glob("*/disk.img") if p.is_file())


def iter_board_profiles() -> Iterable[BoardProfile]:
    return BOARD_PROFILES

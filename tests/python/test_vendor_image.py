"""tools/vendor_image.py: what a vendor file may say and what it turns into."""
import os
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))
import vendor_image as vi  # noqa: E402
import yaml  # noqa: E402


class VendorImageTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.dir = self.tmp / "v"
        shutil.copytree(vi.EXAMPLE, self.dir)
        self.data = yaml.safe_load((self.dir / "vendor.yaml").read_text())
        for f in ("chat", "p"):
            (self.dir / f"{f}.nxllm").write_bytes(b"x")

    def load(self, **change):
        f = self.dir / "vendor.yaml"
        f.write_text(yaml.safe_dump({**self.data, **change}))
        return vi.load(f)

    def refused(self, word, **change):
        with self.assertRaises(vi.Refused) as c:
            self.load(**change)
        self.assertIn(word, str(c.exception))

    def test_example_is_valid_and_turns_on_the_app_runner(self):
        args, env, img = vi.plan(vi.load(vi.EXAMPLE / "vendor.yaml"), self.tmp)
        self.assertEqual(args[0], "image-orangepi-5b")
        self.assertIn("DEVICE_SEED=1", args)
        self.assertIn("DEV_FEATURE=wasm-apps,example-apps", args)
        self.assertEqual(env["NEXUSAI_STARTUP_APP"], "acme-welcome")
        self.assertEqual(img, "nexusai-5b.img")

    def test_branding_has_the_vendor_and_no_device_serial(self):
        spec = self.load()
        vi.prepare(spec, self.tmp / "w")
        d = yaml.safe_load((self.tmp / "w/branding.yaml").read_text())
        self.assertEqual((d["device_name"], d["boot_company"], d["serial_number"]),
                         ("Acme Station", "Acme GmbH", "unset"))
        self.assertNotIn("DigiCyst", (self.tmp / "w/branding.yaml").read_text())
        self.assertEqual((self.tmp / "w/logo.bmp").read_bytes()[:2], b"BM")
        self.assertEqual(set(d), set(yaml.safe_load((ROOT / "branding.yaml").read_text())))

    def test_models_left_out_are_switched_off(self):
        spec = self.load(models={"chat": "chat.nxllm"})
        args, _, _ = vi.plan(spec, self.tmp)
        self.assertEqual(args[0], "image-orangepi-5b-full")
        for want in ("MOE_SLOTS=0", "MOE_PLANNER=0", "CODER_SLOT_PACK=", "STT_IMAGE=0", "QWEN3_SLOT_PACK=", "BITNET_SLOT_PACK="):
            self.assertIn(want, args)

    def test_model_rules(self):
        self.refused("'chat' is needed", models={"planner": "p.nxllm"})
        self.refused("no pack at", models={"chat": "missing.nxllm"})
        self.refused("5-plus only", models={"chat": "chat.nxllm", "qwen3-4b": "p.nxllm"})
        self.refused("5-plus only", models={"chat": "chat.nxllm", "bitnet-2b": "p.nxllm"})
        self.refused("need olmoe-2bit", models={"chat": "chat.nxllm", "olmoe-3bit": "p.nxllm"})
        (self.dir / "a;b.nxllm").write_bytes(b"x")
        self.refused("may hold only", models={"chat": "a;b.nxllm"})

    def test_network(self):
        spec = self.load(network={"address": "10.0.0.2/24", "gateway": "10.0.0.1", "dns": "10.0.0.1"})
        self.assertEqual(vi.plan(spec, self.tmp)[1]["NET_STATIC"], "10.0.0.2/24 gw 10.0.0.1 dns 10.0.0.1")
        self.refused("prefix", network={"address": "10.0.0.2"})
        self.refused("need an address", network={"gateway": "10.0.0.1"})
        self.refused("only the orangepi-5-plus", network={"wifi": {"ssid": "x"}})

    def test_wifi_password_never_reaches_the_make_arguments(self):
        (self.dir / "pw").write_text("super-secret\n")
        spec = self.load(board="orangepi-5-plus", network={"wifi": {"ssid": "x", "password_file": "pw"}})
        args, env, _ = vi.plan(spec, self.tmp)
        self.assertNotIn("super-secret", " ".join(args) + " ".join(env.values()))
        self.assertTrue(env["NEXUSAI_WIFI_PASSWORD_FILE"].endswith("/pw"))

    def test_settings_of_the_callers_shell_do_not_leak_in(self):
        env = vi.plan(self.load(startup_app=None), self.tmp)[1]
        for k in ("NEXUSAI_WIFI_SSID", "NEXUSAI_STARTUP_APP", "NET_STATIC"):
            self.assertEqual(env[k], "")

    def test_nothing_outside_the_vendor_folder_is_read(self):
        secret = self.tmp / "secret"
        secret.write_text("print('secret')")
        inside = "must be inside the vendor folder"
        for path in ("../secret", str(secret)):
            self.refused(inside, brand={"name": "a", "company": "c", "logo": path})
            self.refused(inside, models={"chat": path})
            self.refused(inside, board="orangepi-5-plus", network={"wifi": {"ssid": "x", "password_file": path}})
        self.refused(inside, apps="..", startup_app=None)
        (self.dir / "l.nxllm").symlink_to(secret)
        self.refused(inside, models={"chat": "l.nxllm"})
        (self.dir / "apps/acme-welcome/x.nxg").symlink_to(secret)
        self.refused("links are not allowed")

    def test_the_build_gets_only_the_files_it_embeds(self):
        (self.dir / "apps/acme-welcome/notes.txt").write_text("private")
        spec = self.load()
        vi.prepare(spec, self.tmp / "w")
        self.assertEqual(sorted(f.name for f in (self.tmp / "w/apps/acme-welcome").iterdir()),
                         ["app.profile", "main.py"])
        self.assertEqual(vi.plan(spec, self.tmp / "w")[1]["NEXUSAI_VENDOR_APPS_DIR"], str(self.tmp / "w/apps"))

    def test_the_vendor_sets_how_the_startup_app_behaves(self):
        app = self.dir / "apps/acme-welcome"
        (app / "app.profile").write_text("nxapp 1\nname acme-welcome\nversion 1\non-crash restart\nend\n")
        spec = self.load(startup_keep=True)
        vi.prepare(spec, self.tmp / "w")
        self.assertTrue((self.tmp / "w/apps/acme-welcome/app.profile").is_file())
        self.assertEqual(vi.plan(spec, self.tmp)[1]["NEXUSAI_STARTUP_KEEP"], "1")
        self.assertIn("crash=restart", vi.summary(spec))
        self.assertEqual(vi.plan(self.load(), self.tmp)[1]["NEXUSAI_STARTUP_KEEP"], "")
        self.refused("needs a startup_app", startup_app=None, startup_keep=True)
        self.refused("true or false", startup_keep="yes")
        (app / "app.profile").write_text("nxapp 1\nname other\nversion 1\nend\n")
        self.refused("app.profile: line 2: not the name of the app's folder")

    def test_refusals(self):
        self.refused("unknown setting 'fetures'", fetures=1)
        self.refused("vendor:", vendor="../x")
        self.refused("version:", version="1/2")
        self.refused("board:", board="toaster")
        self.refused("brand.name", brand={"name": 'a"b', "company": "c"})
        self.refused("neither", startup_app="nope")
        os.rename(self.dir / "apps/acme-welcome", self.dir / "apps/door-alert")
        self.refused("example app", startup_app=None)
        (self.dir / "vendor.yaml").write_text("board: a\nboard: b\n")
        with self.assertRaisesRegex(vi.Refused, "twice"):
            vi.load(self.dir / "vendor.yaml")


if __name__ == "__main__":
    unittest.main()

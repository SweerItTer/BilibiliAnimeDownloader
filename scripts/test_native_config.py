from pathlib import Path
import tempfile
import unittest
from unittest import mock

from verify_package import (
    has_forbidden_native_options, inspect_linux, inspect_windows,
    parse_windows_dependencies, validate_package_files,
)


class NativeConfigurationPolicyTests(unittest.TestCase):
    options = ("GPL", "NONFREE", "VERSION3", "FFMPEG", "FFPROBE")

    def test_disabled_and_commented_options_are_not_enabled(self):
        text = "\n".join(
            line
            for name in self.options
            for line in (
                f"!CONFIG_{name}=yes",
                f"#define CONFIG_{name} 0",
                f"# CONFIG_{name}=yes",
                f"// #define CONFIG_{name} 1",
                f"/* #define CONFIG_{name} 1 */",
            )
        )
        self.assertFalse(has_forbidden_native_options(text))

    def test_positive_make_and_c_definitions_are_enabled(self):
        for name in self.options:
            for text in (
                f"CONFIG_{name}=yes",
                f"  CONFIG_{name} = yes # enabled",
                f"#define CONFIG_{name} 1",
                f"  # define CONFIG_{name} 1 /* enabled */",
            ):
                with self.subTest(option=name, configuration=text):
                    self.assertTrue(has_forbidden_native_options(text))

    def test_negative_entry_does_not_hide_later_positive(self):
        for name in self.options:
            with self.subTest(option=name):
                self.assertTrue(
                    has_forbidden_native_options(
                        f"!CONFIG_{name}=yes\n#define CONFIG_{name} 0\nCONFIG_{name}=yes\n"
                    )
                )


class LinuxDependencyPolicyTests(unittest.TestCase):
    def test_only_gui_executable_can_load_its_known_desktop_dependencies(self):
        gui_imports = (
            "libxcb.so.1", "libxkbcommon.so.0", "libxkbcommon-x11.so.0", "libxcb-xkb.so.1",
            "libXau.so.6", "libXdmcp.so.6", "libbsd.so.0", "libmd.so.0",
        )
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            app = root / "bin/bili"
            app.parent.mkdir()
            app.touch()
            lib = root / "lib"
            lib.mkdir()
            for name in ("libavformat.so.62", "libavcodec.so.62", "libavutil.so.60"):
                (lib / name).touch()
            imports = {app: gui_imports}

            def inspect_elf(command, env, cwd):
                file = Path(command[-1])
                if command[0] == "readelf":
                    return "Library runpath: [$ORIGIN/../lib]" if file == app else "Library runpath: [$ORIGIN]"
                return "\n".join(
                    f"{name} => /usr/lib/x86_64-linux-gnu/{name} (0x123)"
                    for name in imports.get(file, ())
                )

            with mock.patch("verify_package.run", side_effect=inspect_elf):
                inspect_linux(root, {}, product="gui")
                with self.assertRaisesRegex(ValueError, r"unapproved non-package Linux dependency: libxcb\.so\.1"):
                    inspect_linux(root, {})
                imports[app] += ("libcef.so",)
                with self.assertRaisesRegex(ValueError, r"unapproved non-package Linux dependency: libcef\.so"):
                    inspect_linux(root, {}, product="gui")
                imports[app] = gui_imports
                imports[lib / "libavcodec.so.62"] = ("libxcb.so.1",)
                with self.assertRaisesRegex(ValueError, r"unapproved non-package Linux dependency: libxcb\.so\.1"):
                    inspect_linux(root, {}, product="gui")


class WindowsDependencyParsingTests(unittest.TestCase):
    def test_only_bare_dll_names_are_dependencies(self):
        output = (
            "Dump of file D:\\package with spaces\\avcodec-62.dll\n"
            "\n"
            "    KERNEL32.DLL\n"
            "    Unknown-Mixed_1.DlL\n"
        )
        self.assertEqual(
            parse_windows_dependencies(output),
            ["KERNEL32.DLL", "Unknown-Mixed_1.DlL"],
        )

    def test_gui_accepts_its_windows_system_libraries_but_requires_non_system_libraries(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for name in ("bili.exe", "avformat-62.dll", "avcodec-62.dll", "avutil-60.dll"):
                (root / name).write_bytes(b"synthetic import inspection input")
            for product, dependency, accepted in (
                ("gui", "COMCTL32.dll", True),
                ("cli", "COMCTL32.dll", False),
                ("gui", "ICUUC.dll", True),
                ("cli", "ICUUC.dll", False),
                ("gui", "Unknown-Mixed_1.DlL", False),
                ("gui", "WebView2Loader.dll", False),
            ):
                with self.subTest(product=product, dependency=dependency):
                    def imports(command, env, cwd):
                        return f"    {dependency}\n" if Path(command[-1]).name == "bili.exe" else ""

                    with mock.patch("verify_package.shutil.which", return_value="dumpbin"), \
                            mock.patch("verify_package.run", side_effect=imports):
                        if accepted:
                            inspect_windows(root, {}, product=product)
                        else:
                            with self.assertRaisesRegex(ValueError, "unbundled Windows dependency"):
                                inspect_windows(root, {}, product=product)

    def test_package_rejects_browser_runtime_even_when_not_imported(self):
        for filename in ("WebView2Loader.DLL", "msedge.dll", "libcef.dll"):
            with self.subTest(filename=filename), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                payload = root / "versions" / "v-example"
                browser = payload / "runtime"
                browser.mkdir(parents=True)
                (payload / "avcodec-62.dll").write_bytes(b"MZ")
                (browser / filename).write_bytes(b"MZ")
                with self.assertRaisesRegex(ValueError, "browser runtime") as error:
                    validate_package_files(root, payload / "bili.exe", root / "bili.exe")
                self.assertIn(filename, str(error.exception))
                self.assertNotIn("avcodec-62.dll", str(error.exception))


if __name__ == "__main__":
    unittest.main()

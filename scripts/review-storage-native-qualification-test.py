#!/usr/bin/env python3
"""Boundary checks for ephemeral normal-Keychain qualification provisioning."""
import importlib.util
from pathlib import Path
import unittest
import subprocess
import tempfile
import sys
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('native_qualification', Path(__file__).with_name('review-storage-native-qualification.py'))
subject = importlib.util.module_from_spec(spec)
spec.loader.exec_module(subject)


class ProvisioningBoundary(unittest.TestCase):
    @unittest.skipUnless(sys.platform == 'darwin', 'native Security.framework helper')
    def test_native_helper_compiles_without_touching_keychain(self):
        with tempfile.TemporaryDirectory() as scratch:
            source = Path(scratch) / 'helper.c'
            source.write_text(subject.KEYCHAIN_HELPER_C)
            result = subprocess.run(['clang','-framework','CoreFoundation','-framework','Security',str(source),'-o',str(Path(scratch)/'helper')], capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode,0,result.stderr)

    def test_account_set_must_be_exact_before_external_work(self):
        entries = {name: b'canary' for name in subject.ACCOUNTS}
        for invalid in [dict(entries, unrelated=b'x'), {k: v for k,v in entries.items() if k != subject.ACCOUNTS[0]}]:
            with patch.object(subject.subprocess, 'run') as command:
                with self.assertRaises(ValueError):
                    with subject.normal_keychain_credentials(Path('/unused'), invalid):
                        self.fail('invalid credentials reached external work')
                command.assert_not_called()

    def test_empty_or_oversized_value_rejected_before_external_work(self):
        for value in [b'', b'x' * 65537]:
            entries = {name: b'canary' for name in subject.ACCOUNTS}
            entries[subject.ACCOUNTS[0]] = value
            with patch.object(subject.subprocess, 'run') as command:
                with self.assertRaises(ValueError):
                    with subject.normal_keychain_credentials(Path('/unused'), entries):
                        self.fail('invalid value reached external work')
                command.assert_not_called()

    def test_frames_count_bytes_and_preserve_newline_and_unicode(self):
        entries = {name: 'closed\nсекрет'.encode() for name in subject.ACCOUNTS}
        wire = subject.wire_entries(entries)
        for name in subject.ACCOUNTS:
            first, wire = wire.split(b'\n',1)
            self.assertEqual(first.decode(), name)
            size, wire = wire.split(b'\n',1)
            size = int(size)
            self.assertEqual(wire[:size], entries[name])
            wire = wire[size:]
        self.assertEqual(wire,b'')


if __name__ == '__main__':
    unittest.main()

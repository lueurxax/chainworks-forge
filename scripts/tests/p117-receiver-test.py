#!/usr/bin/env python3
"""Check the independent acceptance oracle over real HTTP and persisted bytes."""
import hashlib
import importlib.util
import json
from pathlib import Path
import sqlite3
import sys
import tempfile
import unittest
import urllib.error
import urllib.request

SCRIPT = Path(__file__).resolve().parents[1] / 'p117_acceptance.py'
spec = importlib.util.spec_from_file_location('p117_acceptance', SCRIPT)
module = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = module
spec.loader.exec_module(module)


class ReceiverOracle(unittest.TestCase):
    def test_verified_http_receipt_and_persisted_bytes(self):
        with tempfile.TemporaryDirectory(prefix='p117-oracle-') as name:
            folder = Path(name) / 'receiver'
            with module.receiver(folder) as url:
                data = b'independent binary artifact\x00\xff'
                def send(body):
                    request = urllib.request.Request(url, data=body, headers={'Idempotency-Key': 'fixture-operation-1'})
                    with urllib.request.urlopen(request, timeout=10) as response:
                        return json.load(response)
                first = send(data)
                request = urllib.request.Request(url, headers={'Idempotency-Key': 'fixture-operation-1'})
                with urllib.request.urlopen(request, timeout=10) as response:
                    self.assertEqual(json.load(response), first)
                original = folder / first['upload_id']
                original_identity = original.stat().st_ino
                repeated = send(data)
                self.assertEqual(first, repeated)
                self.assertEqual(first['sha256'], hashlib.sha256(data).hexdigest())
                self.assertEqual(first['byte_length'], len(data))
                self.assertEqual((folder / first['upload_id']).read_bytes(), data)
                try:
                    send(b'changed payload under same operation')
                except urllib.error.HTTPError as error:
                    self.assertEqual(error.code, 409)
                else:
                    raise AssertionError('changed publication must conflict')
                self.assertEqual(original.stat().st_ino, original_identity)
                self.assertEqual(original.read_bytes(), data)
                self.assertEqual(list(folder.glob('*.incoming')), [])
            with sqlite3.connect(folder / 'receiver.db') as database:
                self.assertEqual(database.execute('SELECT COUNT(*) FROM uploads').fetchone()[0], 1)
                self.assertEqual(database.execute('SELECT COUNT(*) FROM requests').fetchone()[0], 3)


if __name__ == '__main__':
    unittest.main()

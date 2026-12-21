#!/usr/bin/env python3
"""False-positive guards for the native isolation gate."""
import importlib.util
import json
from pathlib import Path
import unittest
import tempfile
from unittest.mock import patch
p=Path(__file__).with_name('execution-isolation-gate.py')
spec=importlib.util.spec_from_file_location('isolation_gate',p)
gate=importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)
class GateChecks(unittest.TestCase):
    def test_refuses_zero_tests_and_failure(self):
        for code, text in [(0,'test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 8 filtered out;'),
                           (1,'test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;'),
                           (0,'test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out;'),
                           (0,'a log without a Rust result')]:
            with self.subTest(text=text), self.assertRaises(RuntimeError): gate.executed_tests(code,text)
    def test_counts_only_real_success(self):
        self.assertEqual(gate.executed_tests(0,'test result: ok. 18 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out;'),18)
    def test_artifact_must_be_named_native_test(self):
        row={'reason':'compiler-artifact','target':{'name':'source_confinement','kind':['test']},'executable':'/tmp/native-test'}
        self.assertEqual(gate.test_artifact(json.dumps(row),'source_confinement'),Path('/tmp/native-test'))
        for bad in [{**row,'target':{'name':'wrong','kind':['test']}},{**row,'executable':None}, {**row,'target':{'name':'source_confinement','kind':['lib']}}]:
            with self.subTest(bad=bad), self.assertRaises(RuntimeError):gate.test_artifact(json.dumps(bad),'source_confinement')
    def test_nondefault_target_cannot_attest_stale_default_binary(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp); old=root/'debug/control-plane';fresh=root/'triple/debug/control-plane';test=root/'triple/debug/deps/daemon-test';out=root/'evidence'
            for path,data in [(old,b'stale'),(fresh,b'fresh'),(test,b'test')]:
                path.parent.mkdir(parents=True,exist_ok=True);path.write_bytes(data)
            out.mkdir()
            row={'reason':'compiler-artifact','target':{'name':'control-plane','kind':['bin']},'manifest_path':str(gate.ROOT/'control-plane/crates/daemon/Cargo.toml')}
            production={**row,'profile':{'test':False},'executable':str(fresh)}
            testing={**row,'profile':{'test':True},'executable':str(test)}
            with patch.object(gate,'capture',side_effect=[json.dumps(production),json.dumps(testing)]),patch.object(gate.storage,'fingerprint',return_value='a'*64),patch.object(gate.storage,'prepare_gate_artifact'),patch.object(gate.subprocess,'check_output',return_value='CARGO_TARGET_DIR='+tmp):
                bridge,_=gate.build_artifacts(out,{})
            self.assertEqual(bridge.read_bytes(),b'fresh')
    def test_production_executable_is_from_this_build(self):
        manifest=str(gate.ROOT / 'control-plane/crates/daemon/Cargo.toml')
        row={'reason':'compiler-artifact','target':{'name':'control-plane','kind':['bin']},'profile':{'test':False},'manifest_path':manifest,'executable':'/tmp/target/aarch64-apple-darwin/debug/control-plane'}
        self.assertEqual(gate.production_artifact(json.dumps(row)),Path(row['executable']))
        for bad in [{**row,'manifest_path':'/wrong/Cargo.toml'},{**row,'profile':{'test':True}},{**row,'target':{'name':'control-plane','kind':['test']}}]:
            with self.subTest(bad=bad), self.assertRaises(RuntimeError):gate.production_artifact(json.dumps(bad))
    def test_ambiguous_test_artifacts_refused(self):
        row={'reason':'compiler-artifact','target':{'name':'control-plane','kind':['bin']},'profile':{'test':True},'executable':'/tmp/test-one'}
        second={**row,'executable':'/tmp/test-two'}
        with self.assertRaises(RuntimeError):gate.test_artifact('\n'.join(map(json.dumps,[row,second])),'control-plane')
if __name__=='__main__':unittest.main()

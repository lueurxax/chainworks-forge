#!/usr/bin/env python3
import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location("source_keychain", Path(__file__).with_name("execution-isolation-keychain-check.py"))
subject = importlib.util.module_from_spec(spec)
spec.loader.exec_module(subject)

class NativeSelectionTests(unittest.TestCase):
    def output(self, name=None, summary="1 passed; 0 failed; 0 ignored; 0 measured; 14 filtered out"):
        return f"running 1 test\ntest {name or subject.TEST_NAME} ... ok\n\ntest result: ok. {summary}; finished in 0.1s\n"

    def test_exact_signed_entry_is_required(self):
        self.assertEqual(subject.verify_execution(0, self.output())["test_name"], subject.TEST_NAME)

    def test_zero_tests_is_not_a_signed_pass(self):
        with self.assertRaises(RuntimeError):
            subject.verify_execution(0, "running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 15 filtered out; finished in 0.0s\n")

    def test_unrelated_test_cannot_supply_signed_proof(self):
        with self.assertRaises(RuntimeError):
            subject.verify_execution(0, self.output(name="another_test"))

    def test_ignored_entry_is_not_a_signed_pass(self):
        with self.assertRaises(RuntimeError):
            subject.verify_execution(0, self.output(summary="0 passed; 0 failed; 1 ignored; 0 measured; 14 filtered out"))

    def test_mixed_selection_is_not_the_required_exact_entry(self):
        with self.assertRaises(RuntimeError):
            subject.verify_execution(0, self.output(summary="2 passed; 0 failed; 0 ignored; 0 measured; 13 filtered out"))

    def test_nonzero_process_cannot_pass_even_with_green_stdout(self):
        with self.assertRaises(RuntimeError):
            subject.verify_execution(1, self.output())

if __name__ == "__main__":
    unittest.main()

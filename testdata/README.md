# testdata

`upgrade_target.wasm` is a copy of `doctest_fixtures/contract.wasm` from
soroban-sdk 28.0.0 (Apache-2.0), itself the SDK's `test_add_u64` test
contract. The unit tests use it as a real WASM to upgrade to when testing the
timelocked `schedule_upgrade` / `execute_upgrade` flow. It is never deployed.

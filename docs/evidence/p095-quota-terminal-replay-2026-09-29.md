# P095 quota facts lost during terminal preclaim replay

Run `49e8cb61-9b8c-4682-9546-b56e75602c23` supplied the original incident evidence. The September 29, 2026 local repair preserved existing quota facts when terminal preclaim replay revisited a failed invocation. The regression fixture covered historical NULL facts and the ordinary retry path. The projection write timeout and fallback reset selection remained open. Provider availability, deployment and live recovery remained unverified. Any operator retry required fresh deadline, run and stage checks. The archived comparison gives the exact baseline identities for the broader failing tests.

[Complete historical record](https://github.com/lueurxax/chainworks-forge/blob/3e9cfb9db451da68be7cfe295d7e7239b4b6cc8d/docs/evidence/p095-quota-terminal-replay-2026-09-29.md) · SHA-256 `d791632b9d12383b8bf5e60b4780b35788995a3ad1a1e44211688f8e4acbb433`

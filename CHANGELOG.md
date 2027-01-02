# Changelog
All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0](https://github.com/cargo-bins/simple-git/compare/v0.3.6...v0.4.0) - 2027-01-02

### Fixed

- upgrade gix to 0.92 ([#211](https://github.com/cargo-bins/simple-git/pull/211))

## [0.3.6](https://github.com/cargo-bins/simple-git/compare/v0.3.5...v0.3.6) - 2026-12-29

### Fixed

- keep the query of an HTTP(S) URL out of logs and errors ([#203](https://github.com/cargo-bins/simple-git/pull/203))

### Other

- *(deps)* Bump taiki-e/install-action from 2.90.16 to 2.91.8 ([#204](https://github.com/cargo-bins/simple-git/pull/204))

## [0.3.5](https://github.com/cargo-bins/simple-git/compare/v0.3.4...v0.3.5) - 2026-12-25

### Added

- add `GitCancellationToken::is_cancelled` ([#199](https://github.com/cargo-bins/simple-git/pull/199))

### Other

- replace derive_destructure2 with mem::DropGuard ([#200](https://github.com/cargo-bins/simple-git/pull/200))

## [0.3.4](https://github.com/cargo-bins/simple-git/compare/v0.3.3...v0.3.4) - 2026-12-24

### Added

- Give the errors of a `GitError` to the caller ([#194](https://github.com/cargo-bins/simple-git/pull/194))
- Let callers pass in the HTTP client ([#192](https://github.com/cargo-bins/simple-git/pull/192))

### Other

- Raise the MSRV to 1.100 and use the never type ([#195](https://github.com/cargo-bins/simple-git/pull/195))

## [0.3.3](https://github.com/cargo-bins/simple-git/compare/v0.3.2...v0.3.3) - 2026-12-14

### Added

- make sirocco inflate an opt-out default feature, zlib-sirocco ([#185](https://github.com/cargo-bins/simple-git/pull/185))

### Other

- Bump taiki-e/install-action from 2.90.3 to 2.90.16 ([#183](https://github.com/cargo-bins/simple-git/pull/183))

## [0.3.2](https://github.com/cargo-bins/simple-git/compare/v0.3.1...v0.3.2) - 2026-12-06

### Fixed

- reject userinfo in git:// and file:// URLs with it redacted ([#178](https://github.com/cargo-bins/simple-git/pull/178))

## [0.3.1](https://github.com/cargo-bins/simple-git/compare/v0.3.0...v0.3.1) - 2026-11-28

### Other

- Redact userinfo in GitUrl parse errors ([#175](https://github.com/cargo-bins/simple-git/pull/175))

## [0.3.0](https://github.com/cargo-bins/simple-git/compare/v0.2.40...v0.3.0) - 2026-11-28

### Breaking changes

- `GitUrl`'s `Display` and `Debug` now replace an HTTP(S) user name and any password with `redacted`; use the new `GitUrl::unredacted()` for the full URL to pass on ([#173](https://github.com/cargo-bins/simple-git/pull/173))

## [0.2.40](https://github.com/cargo-bins/simple-git/compare/v0.2.39...v0.2.40) - 2026-11-26

### Other

- Add Repository::shallow_clone_reference for branches, tags and revs ([#169](https://github.com/cargo-bins/simple-git/pull/169))
- Add Repository::open/init/fetch_head for sharing cargo index clones ([#168](https://github.com/cargo-bins/simple-git/pull/168))

## [0.2.39](https://github.com/cargo-bins/simple-git/compare/v0.2.38...v0.2.39) - 2026-11-26

### Other

- Bump gix from 0.90.0 to 0.91.0 in the deps group ([#171](https://github.com/cargo-bins/simple-git/pull/171))
- Bump taiki-e/install-action from 2.87.28 to 2.90.3 ([#162](https://github.com/cargo-bins/simple-git/pull/162))
- replace retired macos-14 runner with macos-latest ([#163](https://github.com/cargo-bins/simple-git/pull/163))

## [0.2.38](https://github.com/cargo-bins/simple-git/compare/v0.2.37...v0.2.38) - 2026-10-23

### Other

- Fix shallow_clone does not cancel during fetch and checkout ([#154](https://github.com/cargo-bins/simple-git/pull/154))
- Upgrade gix to version 0.90.0 ([#153](https://github.com/cargo-bins/simple-git/pull/153))
- Bump taiki-e/install-action from 2.87.20 to 2.87.28 ([#150](https://github.com/cargo-bins/simple-git/pull/150))

## [0.2.37](https://github.com/cargo-bins/simple-git/compare/v0.2.36...v0.2.37) - 2026-10-08

### Other

- Update gix dependency version to 0.89.0 ([#146](https://github.com/cargo-bins/simple-git/pull/146))

## [0.2.36](https://github.com/cargo-bins/simple-git/compare/v0.2.35...v0.2.36) - 2026-10-01

### Other

- Add panic safety implementations for GitError ([#141](https://github.com/cargo-bins/simple-git/pull/141))
- Bump gix from 0.87.1 to 0.88.0 in the deps group ([#140](https://github.com/cargo-bins/simple-git/pull/140))
- Bump taiki-e/install-action from 2.86.5 to 2.87.20 ([#137](https://github.com/cargo-bins/simple-git/pull/137))

## [0.2.35](https://github.com/cargo-bins/simple-git/compare/v0.2.34...v0.2.35) - 2026-09-02

### Other

- Bump gix from 0.86.0 to 0.87.0 in the deps group ([#117](https://github.com/cargo-bins/simple-git/pull/117))

## [0.2.34](https://github.com/cargo-bins/simple-git/compare/v0.2.33...v0.2.34) - 2026-07-24

### Other

- Bump gix from 0.85.0 to 0.86.0 in the deps group ([#100](https://github.com/cargo-bins/simple-git/pull/100))

## [0.2.33](https://github.com/cargo-bins/simple-git/compare/v0.2.32...v0.2.33) - 2026-07-16

### Other

- Bump compact_str from 0.9.1 to 0.10.0 in the deps group ([#98](https://github.com/cargo-bins/simple-git/pull/98))

## [0.2.32](https://github.com/cargo-bins/simple-git/compare/v0.2.31...v0.2.32) - 2026-06-25

### Other

- Bump gix from 0.84.0 to 0.85.0 in the deps group ([#97](https://github.com/cargo-bins/simple-git/pull/97))

## [0.2.31](https://github.com/cargo-bins/simple-git/compare/v0.2.30...v0.2.31) - 2026-05-29

### Other

- Bump the deps group with 2 updates ([#93](https://github.com/cargo-bins/simple-git/pull/93))

## [0.2.30](https://github.com/cargo-bins/simple-git/compare/v0.2.29...v0.2.30) - 2026-04-28

### Other

- Bump gix from 0.82.0 to 0.83.0 in the deps group ([#91](https://github.com/cargo-bins/simple-git/pull/91))

## [0.2.29](https://github.com/cargo-bins/simple-git/compare/v0.2.28...v0.2.29) - 2026-04-25

### Other

- Bump gix from 0.81.0 to 0.82.0 in the deps group ([#89](https://github.com/cargo-bins/simple-git/pull/89))

## [0.2.28](https://github.com/cargo-bins/simple-git/compare/v0.2.27...v0.2.28) - 2026-03-23

### Other

- Bump gix from 0.80.0 to 0.81.0 in the deps group ([#87](https://github.com/cargo-bins/simple-git/pull/87))

## [0.2.27](https://github.com/cargo-bins/simple-git/compare/v0.2.26...v0.2.27) - 2026-02-23

### Other

- Bump gix from 0.79.0 to 0.80.0 in the deps group ([#85](https://github.com/cargo-bins/simple-git/pull/85))

## [0.2.26](https://github.com/cargo-bins/simple-git/compare/v0.2.25...v0.2.26) - 2026-02-12

### Other

- Bump gix from 0.78.0 to 0.79.0 in the deps group ([#83](https://github.com/cargo-bins/simple-git/pull/83))

## [0.2.25](https://github.com/cargo-bins/simple-git/compare/v0.2.24...v0.2.25) - 2026-01-23

### Other

- Bump gix from 0.77.0 to 0.78.0 in the deps group ([#81](https://github.com/cargo-bins/simple-git/pull/81))

## [0.2.24](https://github.com/cargo-bins/simple-git/compare/v0.2.23...v0.2.24) - 2026-01-01

### Other

- Bump gix from 0.76.0 to 0.77.0 in the deps group ([#79](https://github.com/cargo-bins/simple-git/pull/79))

## [0.2.23](https://github.com/cargo-bins/simple-git/compare/v0.2.22...v0.2.23) - 2025-12-22

### Other

- Bump the deps group with 2 updates ([#77](https://github.com/cargo-bins/simple-git/pull/77))

## [0.2.22](https://github.com/cargo-bins/simple-git/compare/v0.2.21...v0.2.22) - 2025-11-23

### Other

- Bump gix from 0.74.0 to 0.75.0 in the deps group ([#72](https://github.com/cargo-bins/simple-git/pull/72))
- Bump actions/checkout from 5 to 6 ([#70](https://github.com/cargo-bins/simple-git/pull/70))

## [0.2.21](https://github.com/cargo-bins/simple-git/compare/v0.2.20...v0.2.21) - 2025-10-23

### Other

- Bump gix from 0.73.0 to 0.74.0 in the deps group ([#65](https://github.com/cargo-bins/simple-git/pull/65))
- Bump actions/checkout from 4 to 5 ([#63](https://github.com/cargo-bins/simple-git/pull/63))

## [0.2.20](https://github.com/cargo-bins/simple-git/compare/v0.2.19...v0.2.20) - 2025-07-17

### Other

- Bump gix from 0.71.0 to 0.73.0 in the deps group (#60 #62)

## [0.2.19](https://github.com/cargo-bins/simple-git/compare/v0.2.18...v0.2.19) - 2025-04-05

### Other

- Bump gix from 0.70.0 to 0.71.0 in the deps group ([#58](https://github.com/cargo-bins/simple-git/pull/58))

## [0.2.18](https://github.com/cargo-bins/simple-git/compare/v0.2.17...v0.2.18) - 2025-03-19

### Other

- Add new feature git-max-perf-safe ([#56](https://github.com/cargo-bins/simple-git/pull/56))

## [0.2.17](https://github.com/cargo-bins/simple-git/compare/v0.2.16...v0.2.17) - 2025-02-27

### Other

- Bump compact_str from 0.8.1 to 0.9.0 in the deps group ([#54](https://github.com/cargo-bins/simple-git/pull/54))

## [0.2.16](https://github.com/cargo-bins/simple-git/compare/v0.2.15...v0.2.16) - 2025-01-19

### Other

- Bump the deps group with 2 updates ([#52](https://github.com/cargo-bins/simple-git/pull/52))

## [0.2.15](https://github.com/cargo-bins/simple-git/compare/v0.2.14...v0.2.15) - 2024-12-23

### Other

- Bump gix from 0.68.0 to 0.69.1 in the deps group (#46 #48)

## [0.2.14](https://github.com/cargo-bins/simple-git/compare/v0.2.13...v0.2.14) - 2024-11-24

### Other

- Bump gix from 0.67.0 to 0.68.0 in the deps group ([#39](https://github.com/cargo-bins/simple-git/pull/39))

## [0.2.13](https://github.com/cargo-bins/simple-git/compare/v0.2.12...v0.2.13) - 2024-10-22

### Other

- Bump gix from 0.66.0 to 0.67.0 in the deps group ([#37](https://github.com/cargo-bins/simple-git/pull/37))

## [0.2.12](https://github.com/cargo-bins/simple-git/compare/v0.2.11...v0.2.12) - 2024-08-25

### Other
- Bump gix from 0.64.0 to 0.66.0 in the deps group ([#35](https://github.com/cargo-bins/simple-git/pull/35))

## [0.2.11](https://github.com/cargo-bins/simple-git/compare/v0.2.10...v0.2.11) - 2024-07-25

### Other
- Bump gix from 0.63.0 to 0.64.0 in the deps group ([#33](https://github.com/cargo-bins/simple-git/pull/33))

## [0.2.10](https://github.com/cargo-bins/simple-git/compare/v0.2.9...v0.2.10) - 2024-07-15

### Other
- Add new API `Repository::get_head_commit_hash()` ([#31](https://github.com/cargo-bins/simple-git/pull/31))

## [0.2.9](https://github.com/cargo-bins/simple-git/compare/v0.2.8...v0.2.9) - 2024-07-11

### Other
- Bump compact_str in the deps group across 1 directory ([#29](https://github.com/cargo-bins/simple-git/pull/29))

## [0.2.8](https://github.com/cargo-bins/simple-git/compare/v0.2.7...v0.2.8) - 2024-06-12

### Other
- Usw release-plz in publish.yml ([#26](https://github.com/cargo-bins/simple-git/pull/26))
- use environment for git config ([#25](https://github.com/cargo-bins/simple-git/pull/25))

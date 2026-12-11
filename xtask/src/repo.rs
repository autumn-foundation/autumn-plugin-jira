//! The tasks of this repository. Each CI step runs one of them.

use crate::{SELF_CHECK, Step, Task};

/// The specs of the `verus` task: files, or directories of `.rs` specs.
pub const VERUS_SPECS: &[&str] = &["verus/policy.rs"];

mod checks;
mod shapes;
mod smoke;

/// The tasks, in the order of `cargo xtask list`.
pub const TASKS: &[Task] = &[
    Task {
        name: "fmt",
        about: "Check the format of the workspace and of the ecosystem example.",
        steps: &[
            Step::Cargo(&["fmt", "--all", "--check"]),
            Step::Cargo(&[
                "fmt",
                "--manifest-path",
                "examples/ecosystem/Cargo.toml",
                "--check",
            ]),
        ],
    },
    Task {
        name: "clippy",
        about: "Lint each target with warnings denied.",
        steps: &[Step::Cargo(&[
            "clippy",
            "--locked",
            "--workspace",
            "--all-targets",
            "--all-features",
            "--",
            "-D",
            "warnings",
        ])],
    },
    Task {
        name: "self-check",
        about: "Lint and test the xtask crate: the task table and the CI guards.",
        steps: SELF_CHECK,
    },
    Task {
        name: "doc",
        about: "Build the API docs with warnings denied.",
        steps: &[Step::CargoEnv(
            &[("RUSTDOCFLAGS", "-D warnings")],
            &[
                "doc",
                "--locked",
                "--workspace",
                "--no-deps",
                "--all-features",
            ],
        )],
    },
    Task {
        name: "test",
        about: "Run the workspace tests with all features.",
        steps: &[Step::Cargo(&[
            "test",
            "--locked",
            "--workspace",
            "--all-features",
        ])],
    },
    Task {
        name: "latest-deps",
        about: "Update to the newest compatible releases, then check one version of each shared crate. Changes Cargo.lock: do not commit it.",
        steps: &[
            Step::Cargo(&["update"]),
            Step::Run("one-version", checks::one_version),
        ],
    },
    Task {
        name: "one-version",
        about: "Check one version of each shared crate in the root lock.",
        steps: &[Step::Run("one-version", checks::one_version)],
    },
    Task {
        name: "coverage",
        about: "Run the workspace with coverage (cov.json). Each crate needs 85% of its src lines or more.",
        steps: &[
            Step::Cargo(&[
                "llvm-cov",
                "--locked",
                "--workspace",
                "--all-targets",
                "--all-features",
                "--json",
                "--summary-only",
                "--output-path",
                "cov.json",
                "--ignore-filename-regex",
                "(/tests/|/examples/)",
            ]),
            Step::Run("coverage-gate", checks::coverage_gate),
        ],
    },
    Task {
        name: "doctest",
        about: "Run the doc tests of the workspace.",
        steps: &[Step::Cargo(&[
            "test",
            "--locked",
            "--workspace",
            "--doc",
            "--all-features",
        ])],
    },
    Task {
        name: "spec-shapes",
        about: "Download the Jira spec, write the FakeJira shape fixture and fail on a change.",
        steps: &[Step::Run("spec-shapes", shapes::run)],
    },
    Task {
        name: "example-embedded",
        about: "Run the embedded example.",
        steps: &[Step::Cargo(&[
            "run",
            "--locked",
            "-p",
            "autumn-jira",
            "--example",
            "embedded",
        ])],
    },
    Task {
        name: "smoke-autumn-app",
        about: "Boot the autumn_app example in dev and prod and check it over HTTP. Then check the failed boots.",
        steps: &[Step::Run("smoke-autumn-app", smoke::run)],
    },
    Task {
        name: "example-harvest",
        about: "Run the harvest_workflow example (needs DATABASE_URL).",
        steps: &[Step::Cargo(&[
            "run",
            "--locked",
            "-p",
            "autumn-jira-harvest",
            "--example",
            "harvest_workflow",
        ])],
    },
    Task {
        name: "example-harvest-twice",
        about: "Run the built harvest_workflow example two times at the same time. Run example-harvest first.",
        steps: &[Step::Run("harvest-twice", checks::harvest_twice)],
    },
    Task {
        name: "example-camel",
        about: "Run the camel_route example.",
        steps: &[Step::Cargo(&[
            "run",
            "--locked",
            "-p",
            "autumn-jira-camel",
            "--example",
            "camel_route",
        ])],
    },
    Task {
        name: "msrv-core",
        about: "Check the core crates on their MSRV toolchain (1.89.0).",
        steps: &[Step::Toolchain(
            "1.89.0",
            &[
                "check",
                "--locked",
                "--all-targets",
                "--all-features",
                "-p",
                "autumn-jira",
                "-p",
                "autumn-jira-fake",
            ],
        )],
    },
    Task {
        name: "msrv",
        about: "Check the workspace on the MSRV toolchain (1.97.0).",
        steps: &[Step::Toolchain(
            "1.97.0",
            &[
                "check",
                "--locked",
                "--workspace",
                "--all-targets",
                "--all-features",
            ],
        )],
    },
    Task {
        name: "deps",
        about: "Check one version of each shared crate in both locks, and no ecosystem-only crate in the root lock.",
        steps: &[
            Step::Run("one-version", checks::one_version),
            Step::Run("one-version-ecosystem", checks::one_version_ecosystem),
            Step::Run("root-lock", checks::root_lock),
        ],
    },
    Task {
        name: "verus",
        about: "Build Verus at the pinned commit and verify the policy spec.",
        steps: &[Step::Run("verus", crate::verus::run)],
    },
    Task {
        name: "ecosystem-latest-deps",
        about: "Update the ecosystem lock to the newest compatible releases, then check one version of each shared crate. Do not commit it.",
        steps: &[
            Step::Cargo(&["update", "--manifest-path", "examples/ecosystem/Cargo.toml"]),
            Step::Run("one-version-ecosystem", checks::one_version_ecosystem),
        ],
    },
    Task {
        name: "ecosystem-lock",
        about: "Fail when the ecosystem lock is out of date. The error gives the fix.",
        steps: &[Step::Run("ecosystem-lock", checks::ecosystem_lock)],
    },
    Task {
        name: "ecosystem-one-version",
        about: "Check one version of each shared crate in the ecosystem lock.",
        steps: &[Step::Run(
            "one-version-ecosystem",
            checks::one_version_ecosystem,
        )],
    },
    Task {
        name: "ecosystem-fmt",
        about: "Check the format of the ecosystem example.",
        steps: &[Step::Cargo(&[
            "fmt",
            "--manifest-path",
            "examples/ecosystem/Cargo.toml",
            "--check",
        ])],
    },
    Task {
        name: "ecosystem-clippy",
        about: "Lint the ecosystem example with warnings denied.",
        steps: &[Step::Cargo(&[
            "clippy",
            "--locked",
            "--manifest-path",
            "examples/ecosystem/Cargo.toml",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ])],
    },
    Task {
        name: "ecosystem-test",
        about: "Run the ecosystem example tests (needs JIRA_TEST_DATABASE_URL).",
        steps: &[Step::Cargo(&[
            "test",
            "--locked",
            "--manifest-path",
            "examples/ecosystem/Cargo.toml",
        ])],
    },
    Task {
        name: "ecosystem",
        about: "Run the ecosystem example (needs DATABASE_URL).",
        steps: &[Step::Cargo(&[
            "run",
            "--locked",
            "--manifest-path",
            "examples/ecosystem/Cargo.toml",
        ])],
    },
    Task {
        name: "ecosystem-compose",
        about: "Run the ecosystem example. With no DATABASE_URL, start Postgres 16 with Docker Compose first.",
        steps: &[Step::Run("ecosystem-compose", checks::run_ecosystem)],
    },
    Task {
        name: "ecosystem-msrv",
        about: "Check the ecosystem example on the MSRV toolchain (1.97.0).",
        steps: &[Step::Toolchain(
            "1.97.0",
            &[
                "check",
                "--locked",
                "--manifest-path",
                "examples/ecosystem/Cargo.toml",
                "--all-targets",
            ],
        )],
    },
    Task {
        name: "pre-commit",
        about: "Run fmt, clippy and test. The git hook runs this task.",
        steps: &[Step::Task("fmt"), Step::Task("clippy"), Step::Task("test")],
    },
];

/// The tasks of `cargo xtask ci`, in the order of the CI jobs.
pub const CI: &[&str] = &[
    "fmt",
    "clippy",
    "self-check",
    "doc",
    "one-version",
    "coverage",
    "doctest",
    "example-embedded",
    "smoke-autumn-app",
    "example-harvest",
    "example-harvest-twice",
    "example-camel",
    "msrv-core",
    "msrv",
    "deps",
    "verus",
    "ecosystem-lock",
    "ecosystem-one-version",
    "ecosystem-fmt",
    "ecosystem-clippy",
    "ecosystem-test",
    "ecosystem",
    "ecosystem-msrv",
];

/// The tasks that only run locally. CI does not run them.
pub const LOCAL: &[&str] = &["test", "ecosystem-compose", "pre-commit"];

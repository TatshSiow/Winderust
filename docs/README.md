# Documentation

Winderust is a Windows-only Rust application using CPUI with software rendering,
TOML settings, and English and Traditional Chinese locales.
[AGENTS.md](../AGENTS.md) contains the product contract and required safety checks.

Follow the [branch workflow](development.md#branch-workflow). Use `restruct` for the
architectural migration and separate branches for fixes and features. Integrate
through PRs to `dev`. Reserve `main` for validated releases.

## Find a feature

Search the [feature map](features.md) by UI label or Rust `Page` variant.
Open the relevant source, tests, and linked sections first. For shared code,
use the [source map](architecture.md#source-map) to identify other callers.

## Authoritative guides

| Decision | Owning guide |
| --- | --- |
| Development, validation, dependency updates, and review | [Development guide](development.md) |
| Module ownership, source paths, and navigation | [Architecture](architecture.md) |
| Permitted dependencies and feature changes | [Component rules](architecture.md#component-dependencies) and [architecture checks](development.md#architecture-checks) |
| UI, controls, layout, themes, and interaction | [Design](design.md) |
| Page-specific controls, rule editors, and dialogs | [Settings and feature editors](design-settings.md) |
| Product boundaries and feature proposals | [Project scope](project-scope.md) |
| Feature policy, process safety, ownership, and restoration | [Runtime contracts](runtime-contracts.md) |
| Win32, NT, and WDK implementation evidence | [Windows API reference](windows-api-reference.md) |
| Release preparation, packaging, tagging, and publication | [Release checklist](release-checklist.md) |
| Adaptive Engine policy and presets | [Adaptive Engine implementation](adaptive-engine-implementation.md) |
| Runtime costs, benchmark controls and certification | [Performance engineering](performance.md) |
| Integrated graph, measurements and open release decisions | [Restructuring and M9 review](restructuring-report.md) |
| Migration scenarios and outstanding native checks | [Restructuring acceptance](restructuring-acceptance.md) |
| Performance measurement and limitations | [Adaptive Engine benchmarks](adaptive-engine-benchmark.md) |

Before changing runtime policy or Windows state, read both the feature's runtime
contract and its Windows API guide. For example, App Suspension changes require
checking the [freeze and release rules](runtime-suspension.md#app-suspension-and-cpu-limiter)
and the [Windows calls](windows-suspension.md#app-suspension).

[Contributing](../CONTRIBUTING.md) covers external contributions;
[benchmark instructions](../benchmark/README.md) describe the reusable runners.
Machine-specific reports, raw results, and captures stay local in ignored paths.

## Maintaining documentation

- Update the guide that owns the decision instead of duplicating it across files.
- Keep current contracts, implementation paths, official references, and durable
  design decisions. Preserve undocumented API assumptions and runtime safeguards.
- Keep temporary task notes, command logs, test counts, completed migration reports,
  and superseded audits out of the active guides; Git history retains prior versions.
- Use descriptive filenames and relative links. Keep this index current when a
  guide is added, combined, or removed.

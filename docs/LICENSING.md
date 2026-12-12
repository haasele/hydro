# Licensing

| Item | License |
|---|---|
| Hydro source code (this repository) | FSL-1.1-ALv2 ([`LICENSE`](../LICENSE)), plus [additional permissions](../LICENSE-EXCEPTIONS.md) |
| Each released version, 2 years after release | Apache-2.0 ([`LICENSE-APACHE`](../LICENSE-APACHE)) |
| Programs compiled with the toolchain (incl. embedded runtime) | any terms you choose (compiled output exception) |
| Vendored CPython standard library (`stdlib/`) | PSF license (`stdlib/py/LICENSE`) |
| Vendored Python parser (`crates/hydro-python-parser`) | MIT (own `LICENSE-MIT`) |
| Dependencies | see [`THIRD_PARTY_LICENSES.md`](../THIRD_PARTY_LICENSES.md) |
| Names and logos | [`TRADEMARKS.md`](../TRADEMARKS.md) |

## Why FSL

The goal is that anyone can use, study and improve Hydro freely, while nobody can
take the source and sell a competing runtime/toolchain during the first two years of
each release. Afterwards every release becomes Apache-2.0. Hydro and Tea share the
same license so the combined binaries (Tea embeds the Hydro runtime) have one clear set of
terms.

## Practical answers

- *Can my company use it?* Yes, including production use and internal tooling.
- *Can I ship a program I built with it, commercially, closed source?* Yes.
- *Can I fork it?* Yes, to modify and contribute or for your own use; the fork stays
  under the same license and needs a different name. You may not offer it as a competing
  commercial product or service.
- *Commercial license / enterprise support?* Available from the licensor.

## Maintenance

`THIRD_PARTY_LICENSES.md` is generated: `python3 scripts/third_party_licenses.py`.
Release archives ship `LICENSE`, `LICENSE-APACHE`, `LICENSE-EXCEPTIONS.md`,
`TRADEMARKS.md` and `THIRD_PARTY_LICENSES.md`. This document is not legal advice.

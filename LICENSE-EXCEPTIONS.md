# Additional permissions for Hydro

Hydro is licensed under the **Functional Source License, Version 1.1, ALv2 Future
License** ([`LICENSE`](LICENSE)). As the licensor, The Hydro Authors grant the following
**additional permissions**. They only add rights; nothing here restricts the license.

## 1. Compiled output exception

Programs, executables, libraries and bundles that you create with Hydro or Tea (for
example native executables produced by `tea build` or `tea brew`), **including the
unmodified Hydro runtime library and any other part of the Software that the toolchain
embeds into them**, may be used, copied and distributed by you under any terms you
choose, including proprietary and commercial terms. Distributing such an output is
never a Competing Use. You must keep the copyright and license notices that the
embedded components require (for example those listed in
[`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md)).

## 2. Using Hydro to build and run your own products

The following are Permitted Purposes (this restates the license for clarity): using
Hydro and Tea in your company, in CI/CD, to run production workloads, to build and
operate your own applications and services (including commercial software and
software-as-a-service that is not itself a Python runtime, compiler or toolchain),
for education and research, and in professional services (consulting, training,
support) that you provide to someone who is licensed to use the Software.

## 3. What is not covered

These permissions do not allow you to offer Hydro, Tea, or a modified version of
either as a commercial product or service that substitutes for them or offers the same
or substantially similar functionality (a Competing Use under the license), for
example a competing Python runtime, compiler, toolchain or hosted build service built
from this source code. They also do not grant any trademark rights; see
[`TRADEMARKS.md`](TRADEMARKS.md). A commercial license for such uses, and for
enterprise support, is available from the licensor.

## 4. Third-party and vendored code

Components that carry their own license keep it: the vendored CPython standard
library under `stdlib/` is under the PSF license (`stdlib/py/LICENSE`), the vendored
Python parser (`crates/hydro-python-parser`) is under the MIT license, and every
dependency is listed with its license in [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md).

## 5. Change date

Each version converts to the **Apache License 2.0** on the second anniversary of
the date it was made available (see the license). The text of that license is in
[`LICENSE-APACHE`](LICENSE-APACHE).

This document is not legal advice.

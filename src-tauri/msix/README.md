# Microsoft Store (MSIX) build

The Store build is an MSIX made from a published release's MSIs by
[`package.ps1`](package.ps1), run by
[`.github/workflows/msix.yml`](../../.github/workflows/msix.yml). Tauri makes
MSI and NSIS installers but not MSIX, so this follows Microsoft's manual path:
the release's files, an `AppxManifest.xml` filled from
[`AppxManifest.xml.in`](AppxManifest.xml.in), and MakeAppx from the Windows SDK.

## Running it

Actions > "MSIX (Microsoft Store)" > Run workflow, with a release tag (or empty
for the latest release). The `shorthand-msix` artifact holds one `.msix` per
architecture and a `.msixbundle` with both.

Set these repository variables to the values on Partner Center > Product
management > Product identity before building a package for the Store:

| Variable                      | Partner Center field                    | Example                                   |
| ----------------------------- | --------------------------------------- | ----------------------------------------- |
| `MSIX_IDENTITY_NAME`          | Package/Identity/Name                   | `12345HorizonVector.Shorthand`            |
| `MSIX_PUBLISHER`              | Package/Identity/Publisher              | `CN=00000000-0000-0000-0000-000000000000` |
| `MSIX_PUBLISHER_DISPLAY_NAME` | Package/Properties/PublisherDisplayName | `Horizon Vector Partners LLC`             |
| `MSIX_DISPLAY_NAME`           | Package/Properties/DisplayName          | `Shorthand Meeting Notes`                 |

Unset, placeholders are used: the package installs locally but the Store will
reject it. `MSIX_DISPLAY_NAME` must be one of the product's reserved names, or
the Store rejects the package; after renaming the product, set it to the new
name and rebuild. The Start menu name (`uap:VisualElements`) stays "Shorthand".

## Version numbers

The Store needs a four-part version whose first part is not 0 and whose last
part is 0. The package version is the release version with the major shifted up
by one: `0.12.0` becomes `1.12.0.0`, and `1.0.0` will become `2.0.0.0`, so Store
versions keep increasing. The workflow's `version` input overrides it.

## Updates

A packaged install has MSIX package identity, and
[`shorthand::msix::has_package_identity`](../src/shorthand/msix.rs) turns the
built-in updater off for it: the Store updates it, and Store policy does not
allow an app to update itself.

## Installing a package locally

The packages are unsigned; the Store signs them after certification. To try
one on a PC before that, either:

- Turn on Developer Mode (Settings > System > For developers), unzip the
  `.msix` (it is a zip) and run
  `Add-AppxPackage -Register <folder>\AppxManifest.xml`, or
- Sign it with a test certificate whose subject equals `MSIX_PUBLISHER`, trust
  that certificate under Local Machine > Trusted People, then double-click the
  `.msix`.

## Known gaps

- Start at login: the autostart setting writes an HKCU Run key, which MSIX
  redirects away from the real registry, so it has no effect in a packaged
  install. The packaged equivalent is a `windows.startupTask` manifest
  extension.
- WebView2 is not installed by the package. Windows 11 includes it; a Windows
  10 PC without it can't open the window.

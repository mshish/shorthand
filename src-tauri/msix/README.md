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
| `MSIX_PUBLISHER_DISPLAY_NAME` | Package/Properties/PublisherDisplayName | `Horizon Vector`                          |
| `MSIX_DISPLAY_NAME`           | Package/Properties/DisplayName          | `Shorthand AI Note Taker`                 |

Unset, placeholders are used: the package installs locally but the Store will
reject it. `MSIX_DISPLAY_NAME` must be one of the product's reserved names, or
the Store rejects the package; after renaming the product, set it to the new
name and rebuild. The Start menu name (`uap:VisualElements`) stays "Shorthand".

## Version numbers

The Store needs a four-part version whose first part is not 0 and whose last
part is 0. The package version is the release version with the major shifted up
by one: `0.12.0` becomes `1.12.0.0`, and `1.0.0` will become `2.0.0.0`, so Store
versions keep increasing. The workflow's `version` input overrides it.

## Publishing an update to the Store

The Store product is
[Shorthand AI Note Taker](https://apps.microsoft.com/detail/9PKLH77FMBN1), Store
ID `9PKLH77FMBN1`. These steps come from the submission made on Dec 8, 2026,
which changed only the listing. Uploading a package (step 4) wasn't part of it,
so that step follows Microsoft's documentation as of Dec 31, 2026. Correct its
wording here the first time someone does it.

### 1. Publish the GitHub release

`package.ps1` downloads the x64 and arm64 MSIs from a **published**
`shorthand-vX.Y.Z` release, so a draft isn't enough. The Mac and Linux files
don't matter here.

### 2. Build the package

```sh
gh workflow run msix.yml -R mshish/shorthand -f tag=shorthand-vX.Y.Z
gh run list -R mshish/shorthand -w msix.yml -L 1        # the run's id
gh run download <run id> -R mshish/shorthand -n shorthand-msix -D msix
```

In the run's **Package** step, check that all four `MSIX_*` values are filled in
(an empty one means a placeholder, which the Store rejects), and that the
version on the `Packaging ...` line is higher than the one in the Store.

### 3. Open a submission

1. Sign in to [Partner Center](https://partner.microsoft.com/dashboard) with the
   account that owns the Shorthand product. With another account there is no
   Apps and games workspace, and the product isn't visible.
2. Go to **Apps and games > Shorthand AI Note Taker**.
3. Choose **Start update**. The new submission starts as a copy of the last one.
   If a draft already exists, open it instead.

### 4. Packages

1. Upload `Shorthand_<version>.msixbundle` and wait until it reads
   **Validated**. It holds both architectures, so leave out the two `.msix`
   files.
2. Remove the previous bundle (**Remove**, under its details), so only the new
   one ships.
3. Leave **Device family availability** as it is, and **Make this update
   mandatory** off: it needs Store update calls that the app doesn't make.
   **Roll out update gradually after this submission is published** is optional
   and sends the update to a percentage of customers first.
4. Choose **Save**.

If the upload is rejected, the usual cause is that the package doesn't match
**Product management > Product identity**. See
[If something goes wrong](#if-something-goes-wrong).

### 5. Store listings > English (United States)

Replace **What's new in this version** (1,500 characters, plain text), or the
last release's text stays. Change the description, short description, product
features, or screenshots only if the release made them wrong. Choose **Save**.

### 6. Leave the rest unless something changed

- **Properties:** "This product allows users to make purchases, but does not use
  the Microsoft Store commerce system" stays **unticked**. Revisit the privacy
  answers if the app starts sending or storing something new.
- **Pricing and availability** and **Age ratings** stay "Unchanged".
- **Submission options:** normally "Unchanged". The certification notes carry
  over from the last submission. `runFullTrust` doesn't need explaining again,
  but a newly declared restricted capability does, under **Notes for
  certification**. To pick the moment it goes live, choose **Don't publish this
  submission until I select Publish now**.

### 7. Submit and check

Every section on the overview should read Updated, Unchanged, or Complete. Then
choose **Submit for certification**. The button can look greyed out until the
page finishes loading, so reload once before treating that as a problem.

Certification takes up to three business days, and the listing updates about 15
minutes after it passes. Microsoft emails the account either way. The Store
signs the package and updates installed copies itself.

Then update from the Store on a PC and check the version in Windows Settings,
under Installed apps: 0.14.0 shows as `1.14.0.0`.

### If something goes wrong

- **Identity doesn't match:** compare the four `MSIX_*` repository variables with
  Product identity, character by character, fix them, and run the workflow
  again.
- **"Uses a display name that you have not reserved":** `MSIX_DISPLAY_NAME` isn't
  one of the product's reserved names. It is set to `Shorthand AI Note Taker`,
  the name the Store shows.
- **Failed certification:** the report names the test or policy. Fix it and
  submit again. If the app itself has to change, cut a patch release and package
  that, so the Store version keeps matching the release.
- **A bad version is already out:** customers keep the highest version they
  have, so removing the package only protects new installs. Ship a higher
  version with the fix.

### Doing it from GitHub Actions later

Microsoft's `msstore` CLI (preview) can upload a package and submit it for a
free app that is already live. It needs a Microsoft Entra app with the Manager
role in Partner Center, and four secrets: tenant ID, client ID, client secret,
and seller ID. None of that is set up. Its documentation lists `.msix` and
`.msixupload` as inputs, not `.msixbundle`, so try it with `--noCommit` first,
which leaves the submission as a draft.

Microsoft's own pages:
[publish an update](https://learn.microsoft.com/en-us/windows/apps/publish/publish-your-app/msix/publish-update-to-your-app-on-store),
[package requirements](https://learn.microsoft.com/en-us/windows/apps/publish/publish-your-app/msix/app-package-requirements),
[certification](https://learn.microsoft.com/en-us/windows/apps/publish/publish-your-app/msix/app-certification-process),
[submission options](https://learn.microsoft.com/en-us/windows/apps/publish/publish-your-app/msix/manage-submission-options), and
[GitHub Actions](https://learn.microsoft.com/en-us/windows/apps/publish/msstore-dev-cli/github-actions).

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

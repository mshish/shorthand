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
[Shorthand AI Note Taker](https://apps.microsoft.com/detail/9PKLH77FMBN1). The
steps were checked against Microsoft's documentation on Dec 31, 2026, not
against Partner Center itself. Where a button has another name, go by the
section names.

### 1. Publish the GitHub release first

`package.ps1` downloads the MSIs from a **published** `shorthand-vX.Y.Z`
release. It can't see a draft's files by tag. The Windows x64 and arm64 MSIs
have to be on it; the Mac and Linux files don't matter here.

### 2. Build the package

```sh
gh workflow run msix.yml -R mshish/shorthand -f tag=shorthand-vX.Y.Z
gh run list -R mshish/shorthand -w msix.yml -L 1        # the run's id
gh run download <run id> -R mshish/shorthand -n shorthand-msix -D msix
```

Before uploading, open the run's **Package** step and check:

- `MSIX_IDENTITY_NAME`, `MSIX_PUBLISHER`, `MSIX_PUBLISHER_DISPLAY_NAME` and
  `MSIX_DISPLAY_NAME` are all filled in. An empty one means a placeholder, which
  Partner Center rejects.
- The `Packaging shorthand-vX.Y.Z as ...` line shows the version you expect,
  and it is higher than the one in the Store. Customers only get an update with
  a higher version.

### 3. Create the submission

In [Partner Center](https://partner.microsoft.com/dashboard), open **Shorthand
AI Note Taker** and choose **Start update** in the **Product release** section
(Microsoft's FAQ calls the same button **Update**). The new submission starts as
a copy of the last one, so only these pages need work:

1. **Packages:** upload `Shorthand_<version>.msixbundle`. It holds both
   architectures, so leave out the two `.msix` files. Wait until it reads
   **Validated**. If Partner Center then calls the older package redundant,
   remove the older one. Leave **Device family availability** as it is.
2. **Packages > gradual rollout** (optional): **Roll out update gradually after
   this submission is published** sends the update to a percentage of customers
   first. Leave **Make this update mandatory** off: it needs Store update calls
   that the app doesn't make.
3. **Store listings > English (United States):** replace **What's new in this
   version** (1,500 characters, plain text). It keeps the last release's text
   otherwise. Update **Description** and **Screenshots** if the release changed
   what they show.
4. **Submission options > Notes for certification:** say what changed and how to
   test the app without an account. The notes carry over, so replace old ones.
   `runFullTrust` was approved with the first submission and normally isn't
   reviewed again. A newly declared restricted capability is: say here why the
   app needs it.
5. **Submission options > Publishing hold options:** keep **Publish this
   submission as soon as it passes certification**, or choose **Don't publish
   this submission until I select Publish now** to pick the moment.

Pricing and availability, Properties, and Age ratings carry over. Revisit
**Properties** if what the app sends or stores changed (the privacy policy
answer), and **Age ratings** if the app's content did.

### 4. Submit and check

Choose **Submit for certification**. Certification takes up to three business
days, and the listing updates about 15 minutes after it passes. Microsoft
emails the account when the submission is processed, or when it fails, with the
reason.

Then install or update from the Store on a PC and check the version under
Settings > Apps > Installed apps (`1.14.0.0` for 0.14.0).

### If something goes wrong

- **Wrong display name:** "uses a display name that you have not reserved" means
  `MSIX_DISPLAY_NAME` isn't one of the product's reserved names. Fix the
  variable and run the workflow again.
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

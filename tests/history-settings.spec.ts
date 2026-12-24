import { test, expect, type Page } from "@playwright/test";

/**
 * Fork-only. The History page against a stubbed backend that keeps a long
 * history and applies the retention settings the way
 * `HistoryManager::cleanup_old_entries` does: at once, deleting for good.
 *
 * What these tests hold on to is that a setting only ever deletes after a
 * yes, so they check the stub's entries and not only the dialog.
 */
interface Retention {
  period: string;
  limit: number;
}

async function openHistory(page: Page, retention: Retention, entries = 120) {
  await page.setViewportSize({ width: 680, height: 570 });
  await page.addInitScript(
    ({ retention, count }) => {
      const now = Math.floor(Date.now() / 1000);
      // Newest first, one every six hours.
      let entries = Array.from({ length: count }, (_, i) => ({
        id: count - i,
        file_name: "",
        timestamp: now - i * 6 * 60 * 60,
        saved: false,
        title: "",
        transcription_text: `Entry number ${count - i}: a line of notes from the meeting.`,
        post_processed_text: null,
        post_process_prompt: null,
        post_process_requested: false,
        source: "meeting",
        source_name: null,
        language: null,
        language_source: null,
      }));
      const settings: Record<string, unknown> = {
        onboarding_completed: true,
        telemetry_enabled: false,
        selected_model: "stub-model",
        bindings: {},
        post_process_providers: [],
        post_process_prompts: [],
        custom_words: [],
        save_transcripts: true,
        show_all_settings: false,
        history_limit: retention.limit,
        recording_retention_period: retention.period,
      };
      const kept = (period: string, limit: number) => {
        if (period === "never") return entries;
        if (period === "preserve_limit") return entries.slice(0, limit);
        const days = { days3: 3, weeks2: 14, months3: 90 }[period]!;
        return entries.filter((e) => e.timestamp >= now - days * 86400);
      };
      const cleanUp = () => {
        entries = kept(
          settings.recording_retention_period as string,
          settings.history_limit as number,
        );
      };
      const stub = window as unknown as Record<string, unknown>;
      stub.__history = () => ({
        entries: entries.length,
        limit: settings.history_limit,
        period: settings.recording_retention_period,
      });
      stub.__failCount = false;
      stub.__countDelay = 0;
      stub.__TAURI_OS_PLUGIN_INTERNALS__ = {
        platform: "linux",
        os_type: "linux",
        family: "unix",
        arch: "x86_64",
        exe_extension: "",
        eol: "\n",
        version: "",
      };
      stub.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
      stub.__TAURI_INTERNALS__ = {
        metadata: {
          currentWindow: { label: "main" },
          currentWebview: { windowLabel: "main", label: "main" },
        },
        plugins: { path: { sep: "/" } },
        convertFileSrc: (path: string) => path,
        transformCallback: () => 0,
        invoke: async (cmd: string, args: Record<string, unknown>) => {
          switch (cmd) {
            case "get_app_settings":
              return { ...settings };
            case "get_available_models":
              return [
                {
                  id: "stub-model",
                  name: "Stub Model",
                  description: "",
                  filename: "stub.bin",
                  source: "Local",
                  size_mb: 1,
                  is_downloaded: true,
                  is_downloading: false,
                  partial_size: 0,
                  is_directory: false,
                  engine_type: "TranscribeCpp",
                  accuracy_score: 0.9,
                  speed_score: 0.9,
                  supports_translation: false,
                  is_recommended: true,
                  supported_languages: ["en"],
                  supports_language_selection: false,
                  is_custom: false,
                  supports_streaming: false,
                  supports_language_detection: false,
                },
              ];
            case "get_history_entries": {
              const from = args.cursor
                ? entries.filter((e) => e.id < (args.cursor as number))
                : entries;
              const limit = args.limit as number;
              return {
                entries: from.slice(0, limit),
                has_more: from.length > limit,
              };
            }
            case "count_history_entries_to_delete":
              if (stub.__failCount) throw "database is locked";
              if (stub.__countDelay) {
                await new Promise((done) =>
                  setTimeout(done, stub.__countDelay as number),
                );
              }
              return (
                entries.length -
                kept(args.period as string, args.limit as number).length
              );
            case "update_history_limit":
              settings.history_limit = args.limit;
              cleanUp();
              return null;
            case "update_recording_retention_period":
              settings.recording_retention_period = args.period;
              cleanUp();
              return null;
            case "plugin:event|listen":
              return 0;
            case "get_retired_models":
            case "get_available_microphones":
            case "get_available_output_devices":
            case "get_available_system_audio_devices":
            case "get_active_notices":
              return [];
            default:
              return null;
          }
        },
      };
    },
    { retention, count: entries },
  );
  await page.goto("/");
  await page.getByRole("button", { name: "History", exact: true }).click();
}

const history = (page: Page) =>
  page.evaluate(() =>
    (
      window as unknown as {
        __history: () => { entries: number; limit: number; period: string };
      }
    ).__history(),
  );

const openSettingsTab = (page: Page) =>
  page.getByRole("tab", { name: "Settings" }).click();
const limitField = (page: Page) => page.getByRole("spinbutton");
const dialog = (page: Page) => page.getByRole("dialog");

async function choose(page: Page, from: string, to: string) {
  await page.getByRole("button", { name: from, exact: true }).click();
  await page.getByRole("button", { name: to, exact: true }).click();
}

test.describe("history page", () => {
  test("opens on the list, with the settings one click away", async ({
    page,
  }) => {
    await openHistory(page, { period: "never", limit: 5 });
    await expect(page.getByRole("tab", { name: "History" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    await expect(page.getByText("Entry number 120:")).toBeVisible();
    await expect(limitField(page)).toHaveCount(0);

    // No Advanced switch and no scrolling needed.
    await openSettingsTab(page);
    await expect(page.getByText("Keep history")).toBeInViewport();
    await expect(limitField(page)).toBeInViewport();
    await expect(page.getByText("Entry number 120:")).toHaveCount(0);
  });

  test("a lower number deletes nothing until confirmed", async ({ page }) => {
    await openHistory(page, { period: "preserve_limit", limit: 120 });
    await openSettingsTab(page);
    await limitField(page).fill("50");
    expect(await history(page)).toMatchObject({ entries: 120, limit: 120 });

    await limitField(page).press("Enter");
    await expect(dialog(page)).toContainText("Delete 70 history entries?");
    await expect(dialog(page)).toContainText("latest 50 entries");
    expect(await history(page)).toMatchObject({ entries: 120, limit: 120 });

    // The Enter that saved the number must not also confirm it.
    await page.keyboard.press("Enter");
    await expect(dialog(page)).toBeVisible();
    expect(await history(page)).toMatchObject({ entries: 120, limit: 120 });

    await page.getByRole("button", { name: "Delete 70 entries" }).click();
    await expect(dialog(page)).toHaveCount(0);
    await expect
      .poll(() => history(page))
      .toMatchObject({ entries: 50, limit: 50 });

    await page.getByRole("tab", { name: "History" }).click();
    await expect(page.getByText("Entry number 120:")).toBeVisible();
  });

  test("Cancel and Escape keep the old number and every entry", async ({
    page,
  }) => {
    await openHistory(page, { period: "preserve_limit", limit: 120 });
    await openSettingsTab(page);
    for (const dismiss of [
      () => page.getByRole("button", { name: "Cancel" }).click(),
      () => page.keyboard.press("Escape"),
    ]) {
      await limitField(page).fill("0");
      await limitField(page).press("Enter");
      await expect(dialog(page)).toContainText("Delete 120 history entries?");
      await expect(dialog(page)).toContainText("No entries will be kept.");
      await dismiss();
      await expect(dialog(page)).toHaveCount(0);
      await expect(limitField(page)).toHaveValue("120");
      expect(await history(page)).toMatchObject({ entries: 120, limit: 120 });
    }
  });

  test("an emptied field is not zero", async ({ page }) => {
    await openHistory(page, { period: "preserve_limit", limit: 120 });
    await openSettingsTab(page);
    await limitField(page).fill("");
    await limitField(page).press("Enter");
    await expect(limitField(page)).toHaveValue("120");
    await expect(dialog(page)).toHaveCount(0);
    expect(await history(page)).toMatchObject({ entries: 120, limit: 120 });
  });

  test("leaving for the list mid-change still asks", async ({ page }) => {
    await openHistory(page, { period: "preserve_limit", limit: 120 });
    await openSettingsTab(page);
    // Slow enough for the click to switch tabs first. A quicker answer opens
    // the dialog mid-click, and the page stays on Settings.
    await page.evaluate(() => {
      (window as unknown as { __countDelay: number }).__countDelay = 500;
    });
    await limitField(page).fill("12");
    await page.getByRole("tab", { name: "History" }).click();
    await expect(page.getByText("Entry number 108:")).toHaveCount(1);
    await expect(dialog(page)).toContainText("Delete 108 history entries?");
    expect(await history(page)).toMatchObject({ entries: 120, limit: 120 });
    // The list is already on screen, so it has to drop what was deleted.
    await page.getByRole("button", { name: "Delete 108 entries" }).click();
    await expect(page.getByText("Entry number 108:")).toHaveCount(0);
    await expect(page.getByText("Entry number 109:")).toHaveCount(1);
  });

  test("a change that deletes nothing applies without asking", async ({
    page,
  }) => {
    await openHistory(page, { period: "preserve_limit", limit: 120 });
    await openSettingsTab(page);
    await limitField(page).fill("500");
    await limitField(page).press("Enter");
    await expect.poll(() => history(page)).toMatchObject({ limit: 500 });
    await choose(page, "Latest 500 entries", "Forever");
    await expect.poll(() => history(page)).toMatchObject({ period: "never" });
    // With everything kept, the number has nothing to delete.
    await limitField(page).fill("10");
    await limitField(page).press("Enter");
    await expect.poll(() => history(page)).toMatchObject({ limit: 10 });
    await expect(dialog(page)).toHaveCount(0);
    expect(await history(page)).toMatchObject({ entries: 120 });
  });

  test("a shorter period asks too", async ({ page }) => {
    await openHistory(page, { period: "never", limit: 5 });
    await openSettingsTab(page);
    await choose(page, "Forever", "For 3 days");
    await expect(dialog(page)).toContainText("last 3 days");
    expect(await history(page)).toMatchObject({
      entries: 120,
      period: "never",
    });
    await page.getByRole("button", { name: /^Delete \d+ entries$/ }).click();
    await expect.poll(() => history(page)).toMatchObject({ period: "days3" });
    expect((await history(page)).entries).toBeLessThan(120);
  });

  test("changes nothing when it can't tell what would go", async ({ page }) => {
    await openHistory(page, { period: "preserve_limit", limit: 120 });
    await openSettingsTab(page);
    await page.evaluate(() => {
      (window as unknown as { __failCount: boolean }).__failCount = true;
    });
    await limitField(page).fill("5");
    await limitField(page).press("Enter");
    await expect(page.getByText("nothing was changed").first()).toBeVisible();
    await expect(limitField(page)).toHaveValue("120");
    expect(await history(page)).toMatchObject({ entries: 120, limit: 120 });
  });
});

/**
 * Bun coverage for `settingsStore.updateSetting`: a change that fails puts back
 * its own setting and leaves alone the ones saved while it was failing. Run in a
 * process of its own (`test:unit`): the modules it mocks stay mocked.
 */

import { expect, mock, test } from "bun:test";

const backend = { save_recordings: false, system_audio_enabled: false };
let failDevice = () => {};

mock.module("@/bindings", () => ({
  events: {},
  commands: {
    getAppSettings: async () => ({ status: "ok", data: { ...backend } }),
    getPostProcessApiKeyStatus: async () => ({ status: "ok", data: {} }),
    changeSystemAudioEnabledSetting: () =>
      new Promise((resolve) => {
        failDevice = () => resolve({ status: "error", error: "no device" });
      }),
    changeSaveRecordingsSetting: async (value: boolean) => {
      backend.save_recordings = value;
      return { status: "ok", data: null };
    },
  },
}));
mock.module("@tauri-apps/api/event", () => ({ listen: async () => () => {} }));

test("a failed change rolls back only its own setting", async () => {
  const { useSettingsStore } = await import("./settingsStore");
  const { refreshSettings, updateSetting } = useSettingsStore.getState();
  await refreshSettings();

  const failing = updateSetting("system_audio_enabled", true);
  await updateSetting("save_recordings", true);
  failDevice();
  await failing;

  const shown = useSettingsStore.getState().settings;
  expect(shown?.save_recordings).toBe(true);
  expect(shown?.system_audio_enabled).toBe(false);
});

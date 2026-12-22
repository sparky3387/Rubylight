import assert from "node:assert/strict";
import test, { beforeEach } from "node:test";
import {
  launchViaSteamShortcut,
  resetSteamShortcutStateForTests,
  shortcutGameId,
} from "../src/steam.ts";

const MANAGED_ID = 2774512345;
const MANAGED_NAME = "Nightjar (Decky)";
const FLATPAK_EXE = "/usr/bin/flatpak";

function baseSpec(overrides = {}) {
  return {
    ok: true,
    shortcut_name: MANAGED_NAME,
    exe: FLATPAK_EXE,
    start_dir: "/usr/bin",
    launch_options: "run io.github.ramazankara.nightjar",
    argv: [],
    command: "",
    managed_app_id: null,
    host: null,
    app: null,
    error: null,
    ...overrides,
  };
}

function shortcutOverview(appid, displayName, extra = {}) {
  return {
    appid,
    display_name: displayName,
    BIsShortcut: () => true,
    ...extra,
  };
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

beforeEach(() => {
  resetSteamShortcutStateForTests();
  delete globalThis.SteamClient;
  delete globalThis.appStore;
});

test("shortcutGameId encodes non-Steam shortcut AppIDs cleanly", () => {
  assert.equal(shortcutGameId(2774512345), "11916439784156823552");
  assert.equal(shortcutGameId(2774512345), ((2774512345n << 32n) | 0x02000000n).toString());
});

test("launchViaSteamShortcut falls back cleanly when SteamClient.Apps is unavailable", async () => {
  delete globalThis.SteamClient;
  delete globalThis.appStore;
  let saved = null;
  const result = await launchViaSteamShortcut(
    {
      ok: true,
      shortcut_name: "Nightjar (Decky)",
      exe: "/usr/bin/flatpak",
      start_dir: "/usr/bin",
      launch_options: "run io.github.ramazankara.nightjar",
      argv: [],
      command: "",
      managed_app_id: null,
      host: null,
      app: null,
      error: null,
    },
    async (id) => {
      saved = id;
    },
  );
  assert.deepEqual(result, { launched: false, error: null });
  assert.equal(saved, null);
});

test("launchViaSteamShortcut creates and runs a dedicated shortcut without touching other shortcuts", async () => {
  const calls = [];
  const overviews = new Map([
    [999, { appid: 999, display_name: "Another game", app_type: 1073741824, BIsShortcut: () => true, gameid: "user-shortcut" }],
  ]);
  globalThis.SteamClient = {
    Apps: {
      AddShortcut(name, exe, startDir, launchOptions) {
        calls.push(["AddShortcut", name, exe, startDir, launchOptions]);
        overviews.set(2774512345, {
          appid: 2774512345,
          display_name: name,
          BIsShortcut: () => true,
          gameid: "11916443997761667072",
        });
        return 2774512345;
      },
      SetShortcutName(id, name) {
        calls.push(["SetShortcutName", id, name]);
      },
      SetShortcutExe(id, exe) {
        calls.push(["SetShortcutExe", id, exe]);
      },
      SetShortcutStartDir(id, dir) {
        calls.push(["SetShortcutStartDir", id, dir]);
      },
      SetShortcutLaunchOptions(id, opts) {
        calls.push(["SetShortcutLaunchOptions", id, opts]);
      },
      RunGame(gameId, opts, flags, source) {
        calls.push(["RunGame", gameId, opts, flags, source]);
      },
    },
  };
  globalThis.appStore = {
    GetAppOverviewByAppID(id) {
      return overviews.get(id);
    },
  };

  const savedIds = [];
  const res1 = await launchViaSteamShortcut(
    {
      ok: true,
      shortcut_name: "Nightjar (Decky)",
      exe: "/usr/bin/flatpak",
      start_dir: "/usr/bin",
      launch_options: "run io.github.ramazankara.nightjar stream 'My PC' 'Game A'",
      argv: [],
      command: "",
      managed_app_id: 999, // Stale ID now points at an unrelated shortcut.
      host: "My PC",
      app: "Game A",
      error: null,
    },
    async (id) => {
      savedIds.push(id);
    },
  );
  assert.deepEqual(res1, { launched: true, error: null });
  assert.deepEqual(savedIds, [2774512345]);
  assert.equal(calls.filter((c) => c[0] === "AddShortcut").length, 1);
  assert.ok(calls.every((c) => c[0] === "AddShortcut" || c[1] === 2774512345 || c[0] === "RunGame"));

  calls.length = 0;
  const res2 = await launchViaSteamShortcut(
    {
      ok: true,
      shortcut_name: "Nightjar (Decky)",
      exe: "/usr/bin/flatpak",
      start_dir: "/usr/bin",
      launch_options: "run io.github.ramazankara.nightjar --host 'Other PC'",
      argv: [],
      command: "",
      managed_app_id: 2774512345,
      host: "Other PC",
      app: null,
      error: null,
    },
    async (id) => {
      savedIds.push(id);
    },
  );
  assert.deepEqual(res2, { launched: true, error: null });
  assert.equal(calls.filter((c) => c[0] === "AddShortcut").length, 0);
  assert.deepEqual(calls.find((c) => c[0] === "SetShortcutLaunchOptions"), [
    "SetShortcutLaunchOptions",
    2774512345,
    "run io.github.ramazankara.nightjar --host 'Other PC'",
  ]);
  assert.deepEqual(calls.find((c) => c[0] === "RunGame"), [
    "RunGame",
    "11916443997761667072",
    "",
    -1,
    100,
  ]);
  delete globalThis.SteamClient;
  delete globalThis.appStore;
});

test("SteamOS flatpak-named shortcut is renamed before save and reused on the next launch", async () => {
  const calls = [];
  const overviews = new Map();
  const savedIds = [];

  globalThis.SteamClient = {
    Apps: {
      AddShortcut(name, exe, startDir, launchOptions) {
        calls.push(["AddShortcut", name, exe, startDir, launchOptions]);
        // SteamOS 3.9.5 ignores the name argument and uses the exe basename.
        overviews.set(MANAGED_ID, shortcutOverview(MANAGED_ID, "flatpak", {
          gameid: "steamos-gameid",
        }));
        return MANAGED_ID;
      },
      SetShortcutName(id, name) {
        calls.push(["SetShortcutName", id, name]);
        const overview = overviews.get(id);
        if (overview) overview.display_name = name;
      },
      SetShortcutExe(id, exe) {
        calls.push(["SetShortcutExe", id, exe]);
      },
      SetShortcutStartDir(id, dir) {
        calls.push(["SetShortcutStartDir", id, dir]);
      },
      SetShortcutLaunchOptions(id, opts) {
        calls.push(["SetShortcutLaunchOptions", id, opts]);
      },
      RunGame(gameId, opts, flags, source) {
        calls.push(["RunGame", gameId, opts, flags, source]);
      },
    },
  };
  globalThis.appStore = {
    GetAppOverviewByAppID(id) {
      return overviews.get(id);
    },
  };

  const saveManagedId = async (id) => {
    calls.push(["saveManagedId", id]);
    savedIds.push(id);
  };

  const res1 = await launchViaSteamShortcut(baseSpec(), saveManagedId);
  assert.deepEqual(res1, { launched: true, error: null });
  assert.deepEqual(savedIds, [MANAGED_ID]);
  assert.equal(calls.filter((c) => c[0] === "AddShortcut").length, 1);
  const renameIdx = calls.findIndex((c) => c[0] === "SetShortcutName");
  const saveIdx = calls.findIndex((c) => c[0] === "saveManagedId");
  assert.ok(renameIdx >= 0);
  assert.ok(saveIdx > renameIdx, "SetShortcutName must run before saveManagedId");
  assert.equal(overviews.get(MANAGED_ID).display_name, MANAGED_NAME);
  assert.ok(calls.some((c) => c[0] === "RunGame" && c[1] === "steamos-gameid"));

  calls.length = 0;
  const res2 = await launchViaSteamShortcut(
    baseSpec({
      managed_app_id: MANAGED_ID,
      launch_options: "run io.github.ramazankara.nightjar stream 'My PC' 'Game A'",
    }),
    saveManagedId,
  );
  assert.deepEqual(res2, { launched: true, error: null });
  assert.equal(calls.filter((c) => c[0] === "AddShortcut").length, 0);
  assert.deepEqual(savedIds, [MANAGED_ID]);
  assert.equal(calls.filter((c) => c[0] === "SetShortcutName").length, 1);
  assert.deepEqual(calls.find((c) => c[0] === "RunGame"), [
    "RunGame",
    "steamos-gameid",
    "",
    -1,
    100,
  ]);
});

test("persisted managed AppID pointing at a user flatpak shortcut is not overwritten", async () => {
  const calls = [];
  const overviews = new Map([
    [888, shortcutOverview(888, "flatpak", { gameid: "user-flatpak-gameid" })],
  ]);
  globalThis.SteamClient = {
    Apps: {
      AddShortcut(name, exe, startDir, launchOptions) {
        calls.push(["AddShortcut", name, exe, startDir, launchOptions]);
        overviews.set(MANAGED_ID, shortcutOverview(MANAGED_ID, "flatpak", {
          gameid: "managed-gameid",
        }));
        return MANAGED_ID;
      },
      SetShortcutName(id, name) {
        calls.push(["SetShortcutName", id, name]);
        const overview = overviews.get(id);
        if (overview) overview.display_name = name;
      },
      SetShortcutExe(id, exe) {
        calls.push(["SetShortcutExe", id, exe]);
      },
      SetShortcutStartDir(id, dir) {
        calls.push(["SetShortcutStartDir", id, dir]);
      },
      SetShortcutLaunchOptions(id, opts) {
        calls.push(["SetShortcutLaunchOptions", id, opts]);
      },
      RunGame(gameId, opts, flags, source) {
        calls.push(["RunGame", gameId, opts, flags, source]);
      },
    },
  };
  globalThis.appStore = {
    GetAppOverviewByAppID(id) {
      return overviews.get(id);
    },
  };

  const savedIds = [];
  const res = await launchViaSteamShortcut(
    baseSpec({ managed_app_id: 888 }),
    async (id) => {
      savedIds.push(id);
    },
  );
  assert.deepEqual(res, { launched: true, error: null });
  assert.deepEqual(savedIds, [MANAGED_ID]);
  assert.equal(calls.filter((c) => c[0] === "AddShortcut").length, 1);
  assert.equal(calls.filter((c) => c[1] === 888).length, 0);
  assert.equal(calls.filter((c) => c[0] === "SetShortcutName").length, 1);
  assert.equal(overviews.get(888).display_name, "flatpak");
  assert.equal(overviews.get(888).gameid, "user-flatpak-gameid");
  assert.equal(calls.find((c) => c[0] === "RunGame")[1], "managed-gameid");
});

test("saveManagedId failure retains pending AppID and the retry reuses the shortcut", async () => {
  const calls = [];
  const overviews = new Map();
  globalThis.SteamClient = {
    Apps: {
      AddShortcut(name, exe, startDir, launchOptions) {
        calls.push(["AddShortcut", name, exe, startDir, launchOptions]);
        overviews.set(MANAGED_ID, shortcutOverview(MANAGED_ID, "flatpak", {
          gameid: "retry-gameid",
        }));
        return MANAGED_ID;
      },
      SetShortcutName(id, name) {
        calls.push(["SetShortcutName", id, name]);
        const overview = overviews.get(id);
        if (overview) overview.display_name = name;
      },
      SetShortcutExe(id, exe) {
        calls.push(["SetShortcutExe", id, exe]);
      },
      SetShortcutStartDir(id, dir) {
        calls.push(["SetShortcutStartDir", id, dir]);
      },
      SetShortcutLaunchOptions(id, opts) {
        calls.push(["SetShortcutLaunchOptions", id, opts]);
      },
      RunGame(gameId, opts, flags, source) {
        calls.push(["RunGame", gameId, opts, flags, source]);
      },
    },
  };
  globalThis.appStore = {
    GetAppOverviewByAppID(id) {
      return overviews.get(id);
    },
  };

  let saveAttempts = 0;
  const savedIds = [];
  const saveManagedId = async (id) => {
    saveAttempts += 1;
    calls.push(["saveManagedId", id]);
    if (saveAttempts === 1) {
      throw new Error("Could not save the Nightjar shortcut ID.");
    }
    savedIds.push(id);
  };

  const res1 = await launchViaSteamShortcut(baseSpec(), saveManagedId);
  assert.deepEqual(res1, {
    launched: false,
    error: "Could not save the Nightjar shortcut ID.",
  });
  assert.equal(calls.filter((c) => c[0] === "AddShortcut").length, 1);
  assert.equal(calls.filter((c) => c[0] === "RunGame").length, 0);
  assert.deepEqual(savedIds, []);

  const res2 = await launchViaSteamShortcut(baseSpec(), saveManagedId);
  assert.deepEqual(res2, { launched: true, error: null });
  assert.deepEqual(savedIds, [MANAGED_ID]);
  assert.equal(calls.filter((c) => c[0] === "AddShortcut").length, 1);
  assert.equal(calls.filter((c) => c[0] === "RunGame").length, 1);
  assert.deepEqual(
    calls.filter((c) => c[0] === "SetShortcutName").map((c) => c[1]),
    [MANAGED_ID, MANAGED_ID],
  );
  assert.deepEqual(calls.find((c) => c[0] === "RunGame"), [
    "RunGame",
    "retry-gameid",
    "",
    -1,
    100,
  ]);
});

test("delayed shortcut overview and delayed rename reflection are awaited", async () => {
  const calls = [];
  const overviews = new Map();
  globalThis.SteamClient = {
    Apps: {
      AddShortcut(name, exe, startDir, launchOptions) {
        calls.push(["AddShortcut", name, exe, startDir, launchOptions]);
        setTimeout(() => {
          overviews.set(MANAGED_ID, shortcutOverview(MANAGED_ID, "flatpak", {
            gameid: "delayed-gameid",
          }));
          calls.push(["overviewAppeared", MANAGED_ID]);
        }, 120);
        return MANAGED_ID;
      },
      SetShortcutName(id, name) {
        calls.push(["SetShortcutName", id, name]);
        setTimeout(() => {
          const overview = overviews.get(id);
          if (overview) overview.display_name = name;
          calls.push(["renameReflected", id]);
        }, 120);
      },
      SetShortcutExe(id, exe) {
        calls.push(["SetShortcutExe", id, exe]);
      },
      SetShortcutStartDir(id, dir) {
        calls.push(["SetShortcutStartDir", id, dir]);
      },
      SetShortcutLaunchOptions(id, opts) {
        calls.push(["SetShortcutLaunchOptions", id, opts]);
      },
      RunGame(gameId, opts, flags, source) {
        calls.push(["RunGame", gameId, opts, flags, source]);
      },
    },
  };
  globalThis.appStore = {
    GetAppOverviewByAppID(id) {
      return overviews.get(id);
    },
  };

  const savedIds = [];
  const res1 = await launchViaSteamShortcut(
    baseSpec(),
    async (id) => {
      calls.push(["saveManagedId", id]);
      savedIds.push(id);
    },
  );
  assert.deepEqual(res1, { launched: true, error: null });
  assert.deepEqual(savedIds, [MANAGED_ID]);
  const overviewIdx = calls.findIndex((c) => c[0] === "overviewAppeared");
  const renameIdx = calls.findIndex((c) => c[0] === "SetShortcutName");
  const saveIdx = calls.findIndex((c) => c[0] === "saveManagedId");
  assert.ok(overviewIdx >= 0);
  assert.ok(renameIdx > overviewIdx);
  assert.ok(saveIdx > renameIdx);
  assert.ok(calls.some((c) => c[0] === "RunGame" && c[1] === "delayed-gameid"));

  await sleep(140);
  assert.equal(overviews.get(MANAGED_ID).display_name, MANAGED_NAME);

  calls.length = 0;
  const res2 = await launchViaSteamShortcut(
    baseSpec({ managed_app_id: MANAGED_ID }),
    async () => {
      assert.fail("reused shortcut must not be saved again");
    },
  );
  assert.deepEqual(res2, { launched: true, error: null });
  assert.equal(calls.filter((c) => c[0] === "AddShortcut").length, 0);
});

test("invalid AppIDs returned by AddShortcut are rejected before pending state is set", async () => {
  for (const invalid of [0, Number.NaN, -5, 0x100000000]) {
    resetSteamShortcutStateForTests();
    const calls = [];
    let saves = 0;
    globalThis.SteamClient = {
      Apps: {
        AddShortcut(name, exe, startDir, launchOptions) {
          calls.push(["AddShortcut", name, exe, startDir, launchOptions]);
          return invalid;
        },
        SetShortcutName(id, name) {
          calls.push(["SetShortcutName", id, name]);
        },
        SetShortcutExe(id, exe) {
          calls.push(["SetShortcutExe", id, exe]);
        },
        SetShortcutLaunchOptions(id, opts) {
          calls.push(["SetShortcutLaunchOptions", id, opts]);
        },
        RunGame(gameId) {
          calls.push(["RunGame", gameId]);
        },
      },
    };
    globalThis.appStore = {
      GetAppOverviewByAppID() {
        return null;
      },
    };

    const res = await launchViaSteamShortcut(baseSpec(), async () => {
      saves += 1;
    });
    assert.deepEqual(res, {
      launched: false,
      error: "Steam did not return a valid shortcut AppID for Nightjar.",
    });
    assert.equal(saves, 0);
    assert.equal(calls.filter((c) => c[0] === "SetShortcutName").length, 0);
    assert.equal(calls.filter((c) => c[0] === "RunGame").length, 0);
  }
});

test("missing SetShortcutName falls back cleanly to the backend launcher", async () => {
  let addCalls = 0;
  let saves = 0;
  let runCalls = 0;
  globalThis.SteamClient = {
    Apps: {
      AddShortcut() {
        addCalls += 1;
        return MANAGED_ID;
      },
      SetShortcutExe() {},
      SetShortcutLaunchOptions() {},
      RunGame() {
        runCalls += 1;
      },
    },
  };
  globalThis.appStore = {
    GetAppOverviewByAppID() {
      return null;
    },
  };

  const res = await launchViaSteamShortcut(baseSpec(), async () => {
    saves += 1;
  });
  assert.deepEqual(res, { launched: false, error: null });
  assert.equal(addCalls, 0);
  assert.equal(saves, 0);
  assert.equal(runCalls, 0);
});

test("concurrent overlapping launches serialize and create only one shortcut", async () => {
  const calls = [];
  const overviews = new Map();
  globalThis.SteamClient = {
    Apps: {
      AddShortcut(name, exe, startDir, launchOptions) {
        calls.push(["AddShortcut", name, launchOptions]);
        overviews.set(MANAGED_ID, shortcutOverview(MANAGED_ID, "flatpak", {
          gameid: "concurrent-gameid",
        }));
        return MANAGED_ID;
      },
      SetShortcutName(id, name) {
        calls.push(["SetShortcutName", id, name]);
        const overview = overviews.get(id);
        if (overview) overview.display_name = name;
      },
      SetShortcutExe(id, exe) {
        calls.push(["SetShortcutExe", id, exe]);
      },
      SetShortcutStartDir(id, dir) {
        calls.push(["SetShortcutStartDir", id, dir]);
      },
      SetShortcutLaunchOptions(id, opts) {
        calls.push(["SetShortcutLaunchOptions", id, opts]);
      },
      RunGame(gameId, opts, flags, source) {
        calls.push(["RunGame", gameId, opts, flags, source]);
      },
    },
  };
  globalThis.appStore = {
    GetAppOverviewByAppID(id) {
      return overviews.get(id);
    },
  };

  const savedIds = [];
  const saveManagedId = async (id) => {
    calls.push(["saveManagedId", id]);
    savedIds.push(id);
  };

  const [res1, res2] = await Promise.all([
    launchViaSteamShortcut(baseSpec({ launch_options: "first" }), saveManagedId),
    launchViaSteamShortcut(baseSpec({ launch_options: "second" }), saveManagedId),
  ]);
  assert.deepEqual(res1, { launched: true, error: null });
  assert.deepEqual(res2, { launched: true, error: null });
  assert.deepEqual(savedIds, [MANAGED_ID]);
  assert.equal(calls.filter((c) => c[0] === "AddShortcut").length, 1);
  assert.equal(calls.filter((c) => c[0] === "RunGame").length, 2);
  assert.deepEqual(
    calls.filter((c) => c[0] === "SetShortcutLaunchOptions").map((c) => c[2]),
    ["first", "second"],
  );
  const firstRunIdx = calls.findIndex((c) => c[0] === "RunGame");
  const secondOptionsIdx = calls.findIndex(
    (c) => c[0] === "SetShortcutLaunchOptions" && c[2] === "second",
  );
  assert.ok(firstRunIdx >= 0);
  assert.ok(secondOptionsIdx > firstRunIdx, "second launch must run after the first finishes");
});

test("rejects an unrelated shortcut returned by AddShortcut before calling any setter", async () => {
  const calls = [];
  const overviews = new Map([
    [999, shortcutOverview(999, "Another game", { gameid: "other-game" })],
  ]);
  globalThis.SteamClient = {
    Apps: {
      AddShortcut(name, exe, startDir, launchOptions) {
        calls.push(["AddShortcut", name, exe, startDir, launchOptions]);
        return 999;
      },
      SetShortcutName(id, name) {
        calls.push(["SetShortcutName", id, name]);
      },
      SetShortcutExe(id, exe) {
        calls.push(["SetShortcutExe", id, exe]);
      },
      SetShortcutLaunchOptions(id, opts) {
        calls.push(["SetShortcutLaunchOptions", id, opts]);
      },
      RunGame(gameId) {
        calls.push(["RunGame", gameId]);
      },
    },
  };
  globalThis.appStore = {
    GetAppOverviewByAppID(id) {
      return overviews.get(id);
    },
  };

  let saves = 0;
  const res = await launchViaSteamShortcut(baseSpec(), async () => {
    saves += 1;
  });
  assert.deepEqual(res, {
    launched: false,
    error: "Steam did not confirm the Nightjar shortcut.",
  });
  assert.equal(saves, 0);
  assert.equal(calls.filter((c) => c[0] === "SetShortcutName").length, 0);
  assert.equal(calls.filter((c) => c[0] === "SetShortcutExe").length, 0);
  assert.equal(calls.filter((c) => c[0] === "RunGame").length, 0);
});

test("persisted managed_app_id matching pendingCreatedAppId never bypasses name verification", async () => {
  const calls = [];
  const overviews = new Map();
  let nextId = MANAGED_ID;
  let failSave = true;

  globalThis.SteamClient = {
    Apps: {
      AddShortcut(name, exe, startDir, launchOptions) {
        const id = nextId++;
        calls.push(["AddShortcut", id, name]);
        overviews.set(id, shortcutOverview(id, "flatpak", { gameid: `gid-${id}` }));
        return id;
      },
      SetShortcutName(id, name) {
        calls.push(["SetShortcutName", id, name]);
        const overview = overviews.get(id);
        if (overview) overview.display_name = name;
      },
      SetShortcutExe(id, exe) {
        calls.push(["SetShortcutExe", id, exe]);
      },
      SetShortcutLaunchOptions(id, opts) {
        calls.push(["SetShortcutLaunchOptions", id, opts]);
      },
      RunGame(gameId) {
        calls.push(["RunGame", gameId]);
      },
    },
  };
  globalThis.appStore = {
    GetAppOverviewByAppID(id) {
      return overviews.get(id);
    },
  };

  // First attempt fails during saveManagedId so MANAGED_ID remains pendingCreatedAppId.
  const first = await launchViaSteamShortcut(baseSpec(), async () => {
    if (failSave) {
      failSave = false;
      throw new Error("save failed");
    }
  });
  assert.deepEqual(first, { launched: false, error: "save failed" });

  // Now the shortcut at MANAGED_ID is an unrelated user shortcut named "flatpak".
  overviews.set(MANAGED_ID, shortcutOverview(MANAGED_ID, "flatpak", { gameid: "user-gid" }));
  calls.length = 0;

  const savedIds = [];
  const second = await launchViaSteamShortcut(
    baseSpec({ managed_app_id: MANAGED_ID }),
    async (id) => {
      savedIds.push(id);
    },
  );
  assert.deepEqual(second, { launched: true, error: null });
  assert.deepEqual(savedIds, [MANAGED_ID + 1]);
  assert.ok(
    calls.every((c) => c[0] === "AddShortcut" || c[0] === "RunGame" || c[1] === MANAGED_ID + 1),
    "must not modify the unrelated flatpak shortcut at MANAGED_ID",
  );
  assert.equal(overviews.get(MANAGED_ID).display_name, "flatpak");
});

test("delayed rename reflection (250 ms) is polled on immediate relaunch without duplicating", async () => {
  const calls = [];
  const overviews = new Map();
  globalThis.SteamClient = {
    Apps: {
      AddShortcut(name) {
        calls.push(["AddShortcut", name]);
        overviews.set(MANAGED_ID, shortcutOverview(MANAGED_ID, "flatpak", { gameid: "delayed-gid" }));
        return MANAGED_ID;
      },
      SetShortcutName(id, name) {
        calls.push(["SetShortcutName", id, name]);
        setTimeout(() => {
          const overview = overviews.get(id);
          if (overview) overview.display_name = name;
        }, 250);
      },
      SetShortcutExe(id, exe) {
        calls.push(["SetShortcutExe", id, exe]);
      },
      SetShortcutLaunchOptions(id, opts) {
        calls.push(["SetShortcutLaunchOptions", id, opts]);
      },
      RunGame(gameId) {
        calls.push(["RunGame", gameId]);
      },
    },
  };
  globalThis.appStore = {
    GetAppOverviewByAppID(id) {
      return overviews.get(id);
    },
  };

  const savedIds = [];
  const res1 = await launchViaSteamShortcut(baseSpec(), async (id) => {
    savedIds.push(id);
  });
  assert.deepEqual(res1, { launched: true, error: null });
  // Immediate relaunch while display_name is still "flatpak" until the 250 ms rename settles.
  const res2 = await launchViaSteamShortcut(
    baseSpec({ managed_app_id: MANAGED_ID, launch_options: "second" }),
    async (id) => {
      savedIds.push(id);
    },
  );
  assert.deepEqual(res2, { launched: true, error: null });
  assert.equal(calls.filter((c) => c[0] === "AddShortcut").length, 1);
  assert.deepEqual(savedIds, [MANAGED_ID]);
});

test("transient missing overview after rename failure polls pendingCreatedAppId without duplicating", async () => {
  const calls = [];
  const overviews = new Map();
  let failRenameOnce = true;
  let transientNulls = 0;

  globalThis.SteamClient = {
    Apps: {
      AddShortcut(name, exe, startDir, launchOptions) {
        calls.push(["AddShortcut", name, exe]);
        overviews.set(MANAGED_ID, shortcutOverview(MANAGED_ID, "flatpak", { gameid: "pending-gid" }));
        return MANAGED_ID;
      },
      SetShortcutName(id, name) {
        calls.push(["SetShortcutName", id, name]);
        if (failRenameOnce) {
          failRenameOnce = false;
          throw new Error("rename busy");
        }
        const overview = overviews.get(id);
        if (overview) overview.display_name = name;
      },
      SetShortcutExe(id, exe) {
        calls.push(["SetShortcutExe", id, exe]);
      },
      SetShortcutLaunchOptions(id, opts) {
        calls.push(["SetShortcutLaunchOptions", id, opts]);
      },
      RunGame(gameId) {
        calls.push(["RunGame", gameId]);
      },
    },
  };
  globalThis.appStore = {
    GetAppOverviewByAppID(id) {
      if (id === MANAGED_ID && transientNulls > 0) {
        transientNulls -= 1;
        return null;
      }
      return overviews.get(id);
    },
  };

  const savedIds = [];
  const res1 = await launchViaSteamShortcut(baseSpec(), async (id) => {
    savedIds.push(id);
  });
  assert.deepEqual(res1, { launched: false, error: "rename busy" });
  assert.deepEqual(savedIds, []);

  // Retry sees one transient missing overview before appStore returns the pending shortcut.
  transientNulls = 2;
  const res2 = await launchViaSteamShortcut(baseSpec(), async (id) => {
    savedIds.push(id);
  });
  assert.deepEqual(res2, { launched: true, error: null });
  assert.equal(calls.filter((c) => c[0] === "AddShortcut").length, 1);
  assert.deepEqual(savedIds, [MANAGED_ID]);
});

test("reuses pendingCreatedAppId on retry when overview appears shortly after the initial timeout", async () => {
  const calls = [];
  const overviews = new Map();
  let allowOverview = false;

  globalThis.SteamClient = {
    Apps: {
      AddShortcut(name) {
        calls.push(["AddShortcut", name]);
        return MANAGED_ID;
      },
      SetShortcutName(id, name) {
        calls.push(["SetShortcutName", id, name]);
        const overview = overviews.get(id);
        if (overview) overview.display_name = name;
      },
      SetShortcutExe(id, exe) {
        calls.push(["SetShortcutExe", id, exe]);
      },
      SetShortcutLaunchOptions(id, opts) {
        calls.push(["SetShortcutLaunchOptions", id, opts]);
      },
      RunGame(gameId) {
        calls.push(["RunGame", gameId]);
      },
    },
  };
  globalThis.appStore = {
    GetAppOverviewByAppID(id) {
      return allowOverview ? overviews.get(id) : null;
    },
  };

  // Simulate Date.now advancing past the 5 s wait on the first attempt.
  const realNow = Date.now;
  let fakeNow = 1_000_000;
  Date.now = () => {
    fakeNow += 6000;
    return fakeNow;
  };
  try {
    const res1 = await launchViaSteamShortcut(baseSpec(), async () => {});
    assert.deepEqual(res1, {
      launched: false,
      error: "Steam did not confirm the Nightjar shortcut.",
    });
  } finally {
    Date.now = realNow;
  }

  // Overview arrives just after the timeout (e.g. 5,050 ms), then retry runs.
  overviews.set(MANAGED_ID, shortcutOverview(MANAGED_ID, "flatpak", { gameid: "late-gid" }));
  setTimeout(() => {
    allowOverview = true;
  }, 60);

  const savedIds = [];
  const res2 = await launchViaSteamShortcut(baseSpec(), async (id) => {
    savedIds.push(id);
  });
  assert.deepEqual(res2, { launched: true, error: null });
  assert.equal(calls.filter((c) => c[0] === "AddShortcut").length, 1);
  assert.deepEqual(savedIds, [MANAGED_ID]);
  assert.deepEqual(calls.find((c) => c[0] === "RunGame"), ["RunGame", "late-gid"]);
});

test("aborts launch when final overview conflicts on shortcut type, appid, or display_name", async () => {
  for (const conflicting of [
    { appid: 4242, display_name: "Other App", BIsShortcut: () => true, gameid: "wrong-other-gameid" },
    { appid: MANAGED_ID, display_name: "Another game", BIsShortcut: () => true, gameid: "wrong-same-id" },
    { appid: 7777, display_name: "Native Steam Game", BIsShortcut: () => false, gameid: "7777" },
    { appid: MANAGED_ID, display_name: "Nightjar (Decky)", BIsShortcut: () => false, gameid: "not-a-shortcut" },
  ]) {
    resetSteamShortcutStateForTests();
    const calls = [];
    let lookupCount = 0;
    globalThis.SteamClient = {
      Apps: {
        AddShortcut() {
          return MANAGED_ID;
        },
        SetShortcutName() {},
        SetShortcutExe() {},
        SetShortcutLaunchOptions() {},
        RunGame(gameId) {
          calls.push(["RunGame", gameId]);
        },
      },
    };
    globalThis.appStore = {
      GetAppOverviewByAppID(id) {
        lookupCount += 1;
        if (lookupCount === 1) {
          return shortcutOverview(id, "flatpak", { gameid: "good-gid" });
        }
        return conflicting;
      },
    };

    const res = await launchViaSteamShortcut(baseSpec(), async () => {});
    assert.deepEqual(res, {
      launched: false,
      error: "Steam did not confirm the Nightjar shortcut.",
    });
    assert.deepEqual(calls, []);
  }
});

// Sample window states for the test-only demo page, named as in the approved design
// (design/2-helper-window/index.html). Every name is invented.
import type { ProblemsView, RaidChoice, ReservesView, SyncStatus } from "../bridge";
import type { ActivityEvent } from "./activity";
import type { AppState, KeyStep, View } from "./app";
import type { ChainRow, ChainState } from "./chain";
import type { FolderStep } from "./folder";
import { applyRaids, withChoice, withFolder } from "./realWindow";
import { addonFailedEvent, addonRow, addonUpdatedEvent, type AddonUpdate } from "./addonUpdate";
import { withSync } from "./sync";
import { withProblems } from "./problems";
import { updateFailedEvent, type HelperUpdate } from "./update";

export interface DemoState {
  app: AppState;
  view?: View;
}

const MAC = "/Applications/World of Warcraft";
const WIN = "D:\\Games\\World of Warcraft";

const MIN = 60_000;
const PEOPLE = ["Aldric Vane", "Thessaly Ward", "Corvin Ashby", "Mirela Stone", "Bram Hollow", "Isolde Fenn"];
const LOOT: [string, string][] = [
  ["Aged Core Leather Gloves", "Lucifron"],
  ["Gauntlets of Might", "Lucifron"],
  ["Striker’s Mark", "Magmadar"],
  ["Earthshaker", "Magmadar"],
  ["Sabatons of Might", "Gehennas"],
];

function times(...parts: [string, string][]): Node[] {
  return parts.map(([name, when]) => {
    const row = document.createElement("div");
    row.className = "row";
    const a = document.createElement("span");
    a.className = "caption";
    a.textContent = name;
    const spacer = document.createElement("span");
    spacer.className = "spacer";
    const b = document.createElement("span");
    b.className = "caption tabular";
    b.textContent = when;
    row.append(a, spacer, b);
    return row;
  });
}

function note(value: string): Node {
  const p = document.createElement("p");
  p.className = "caption";
  p.textContent = value;
  return p;
}

const ok = (word: string, detail: string, under?: Node[]): ChainRow => ({ tone: "ok", word, detail, under });

/** `n` events, newest first, counting back from 11:58 PM today in 4–5 minute steps. */
function activity(n: number, extra: ActivityEvent[] = []): ActivityEvent[] {
  const end = new Date();
  end.setHours(23, 58, 0, 0);
  const list = [...extra];
  for (let i = 0; list.length < n - 2; i++) {
    const [strong, meta] = LOOT[i % LOOT.length] as [string, string];
    list.push({ at: 0, tone: "ok", kind: "Sent", strong, text: `to ${PEOPLE[i % PEOPLE.length]}`, meta });
  }
  list.push({ at: 0, tone: "ok", kind: "Reserves written", text: "for Molten Core and Blackwing Lair. Type /reload in game." });
  list.push({ at: 0, tone: "ok", kind: "Connected", text: "to the guild site." });
  return list.slice(0, n).map((e, j) => ({ ...e, at: end.getTime() - (j * 4 + (j % 3)) * MIN }));
}

const reserves = () =>
  ok("In the game", "Next 12 hours", times(["Molten Core", "Tue 9:00 PM CDT"], ["Blackwing Lair", "Tue 11:30 PM CDT"]));
const awards = (word: string, tone: ChainRow["tone"], detail: string): ChainRow => ({
  tone,
  word,
  detail,
  under: [note("Picked in game. Change it on the add-on’s Sync tab.")],
});

const working: ChainState = {
  site: ok("Connected", "Connected as Aldric"),
  folder: ok("Found", ".../World of Warcraft/_classic_"),
  addon: ok("Installed", "Version 1.3.2"),
  reserves: reserves(),
  awards: awards("Sending", "ok", "Going to Molten Core"),
};

/** The first-run key step before anything is connected. */
const keyStep = (key: KeyStep): DemoState => ({
  app: {
    status: { tone: "closed", word: "Not set up", title: "Not connected yet" },
    chain: {
      site: { tone: "closed", word: "Not connected", detail: "No helper key yet" },
      folder: ok("", ""),
      addon: ok("", ""),
      reserves: ok("", ""),
      awards: ok("", ""),
    },
    activity: [],
    sentTonight: 0,
    setup: { key },
  },
});
const KEY = "bfh_3kZ9q2Lw8VtR4mXc7Pn1";
const keyError = (error: string, action?: string) => keyStep({ value: KEY, checking: false, error, action });

/** Step 2 with the key already in, as in the design's `folder-*` states. */
const folderStep = (folder: FolderStep): DemoState => ({
  app: {
    status: { tone: "closed", word: "Not set up", title: "Not connected yet" },
    chain: {
      site: ok("Connected", "Connected as Aldric"),
      folder: { tone: "closed", word: "Step 2", detail: "Choose the game folder" },
      addon: ok("", ""),
      reserves: ok("", ""),
      awards: ok("", ""),
    },
    activity: [],
    sentTonight: 0,
    setup: { key: { value: "", checking: false } },
    folder,
  },
});

/** A working window with `sync` on top, drawn by the real sync code (the design's sync states). */
const syncing = (sync: SyncStatus, list: ActivityEvent[], sent: number): DemoState => {
  const base: AppState = {
    status: { tone: "ok", word: "Ready", title: "Ready for tonight" },
    chain: working,
    activity: list.map((e, i) => ({ ...e, at: Date.now() - i * 4 * MIN })),
    sentTonight: sent,
    gamePath: `${MAC}/_classic_`,
    helperVersion: "0.2.1",
    addonVersion: "1.3.2",
  };
  const inert = { addKey() {}, openLootLog() {} };
  return { app: withSync(base, sync, inert, new Map([[19019, "Bindings of the Windseeker"]])) };
};

/** The window with raids listed and `reserves` written, drawn by the real window code. */
const written = (
  reserves: ReservesView,
  list: ActivityEvent[],
  minutes: number[],
  names = ["Molten Core", "Blackwing Lair"],
  hour = 20,
): DemoState => {
  const at = (h: number, m: number) => new Date().setHours(h, m, 0, 0);
  const startsAt = (h: number, m: number) => Math.floor(new Date().setHours(h, m, 0, 0) / 1000);
  const raids = names.map((name, i) => ({
    id: `r${i}`, code: "c", name, startsAt: startsAt(hour + 1 + i * 2, i * 30), durationMin: 180, instance: null, hasLootTable: true,
  }));
  const state = applyRaids(
    {
      status: { tone: "ok", word: "Connected", title: "Connected to the guild site" },
      chain: { ...working, awards: { tone: "closed", word: "None yet", detail: "They send as they’re handed out" } },
      activity: list.map((e, i) => ({ ...e, at: at(hour, minutes[i] ?? 0) })),
      sentTonight: 0,
    },
    { state: { kind: "fresh" }, raids },
    reserves,
  );
  return { app: state };
};
const both = ["Molten Core", "Blackwing Lair"];
const ready = (): DemoState => written({ state: { kind: "inGame", raids: both }, changes: 1, first: true, problem: null }, [wrote, joined], [12, 11]);
/** The ready window with how the raid was chosen, drawn by the real code (the design's `chosen`, `not-loaded` … states). */
const choosing = (over: Partial<RaidChoice>, live = false): DemoState => {
  const { app } = ready();
  const savedAt = Math.floor(new Date().setHours(20, 47, 0, 0) / 1000);
  const raidList = both.map((name, i) => ({
    id: `r${i}`, code: "c", name, startsAt: savedAt + 3600, durationMin: 180, instance: null, hasLootTable: true,
  }));
  const choice = { activeBy: "chosen", activeRaid: "r0", chosenBy: "Aldric", savedAt, ...over };
  const going = live ? { awardsRaid: { id: "r0", name: "Molten Core" }, sentTonight: 14 } : {};
  return { app: withChoice({ ...app, ...going, choice, raidList }, savedAt * 1000 + 60_000) };
};
/** The ready window with the helper's update card, as in the design's `helper-*` states. */
const helperUpdate = (update: HelperUpdate, extra: ActivityEvent[] = []): DemoState => {
  const { app } = ready();
  const activity = [...extra.map((e) => ({ ...e, at: new Date().setHours(20, 20, 0, 0) })), ...app.activity];
  return { app: { ...app, update, helperVersion: "0.2.1", activity } };
};
/** The ready window with the Add-on row in an update's state, as in the design's `addon-*` states. */
const addonUpdate = (update: AddonUpdate, installed: string, extra?: ActivityEvent): DemoState => {
  const { app } = ready();
  const inert = { install() {}, later() {}, notes() {} };
  const chain = { ...app.chain, addon: addonRow(app.chain.addon, update, installed, inert) };
  const activity = extra ? [{ ...extra, at: new Date().setHours(20, 26, 0, 0) }, ...app.activity] : app.activity;
  return { app: { ...app, chain, activity } };
};
const wrote: ActivityEvent = { at: 0, tone: "ok", kind: "Reserves written", text: "for Molten Core and Blackwing Lair. Type /reload in game." };
const joined: ActivityEvent = { at: 0, tone: "ok", kind: "Connected", text: "to the guild site." };

const problemAt = (hour: number, minute: number) => Math.floor(new Date().setHours(hour, minute, 0, 0) / 1000);
const problem = (kind: "refused" | "waiting", hour: number, minute: number, over: Partial<ProblemsView["raids"][number]["records"][number]> = {}) => ({
  id: `${hour}-${minute}-${kind}`,
  kind,
  at: problemAt(hour, minute),
  item: kind === "refused" ? "Striker’s Mark" : "Earthshaker",
  character: kind === "refused" ? "Bram Hollow" : "Tobin Reyes",
  unnamed: false,
  reason: kind === "refused" ? "It clashes with an award the site already has." : "until the award reaches the site.",
  sender: kind === "refused" ? "Isolde Fenn" : null,
  yours: false,
  ...over,
});
type DemoProblemsRaid = Omit<ProblemsView["raids"][number], "endsAt"> & { endsAt?: number };
const problemsView = (raids: DemoProblemsRaid[], stale = false): ProblemsView => ({
  raids: raids.map((raid) => ({ ...raid, endsAt: raid.endsAt ?? problemAt(1, 0) })),
  refusedCount: raids.flatMap((raid) => raid.records).filter((record) => record.kind === "refused").length,
  waitingCount: raids.flatMap((raid) => raid.records).filter((record) => record.kind === "waiting").length,
  checkedAt: problemAt(23, stale ? 42 : 58),
  staleAt: stale ? problemAt(23, 42) : null,
});
const problemsDemo = (view: ProblemsView, full = false): DemoState => {
  const base: AppState = {
    status: { tone: "ok", word: "Sending", title: "Everything’s working" },
    chain: working,
    activity: activity(16),
    sentTonight: 14,
  };
  const app = withProblems(base, view, { openAll() {}, openLootLog() {} });
  return { app, ...(full ? { view: "problems" as const } : {}) };
};

export const demoStates: Record<string, DemoState> = {
  live: {
    app: {
      status: { tone: "ok", word: "Sending", title: "Everything’s working" },
      chain: working,
      activity: activity(16),
      sentTonight: 14,
    },
  },
  "live-full": {
    view: "activity",
    app: {
      status: { tone: "ok", word: "Sending", title: "Everything’s working" },
      chain: working,
      activity: activity(50),
      sentTonight: 48,
    },
  },
  problems: problemsDemo(problemsView([{ id: "mc", name: "Molten Core", startsAt: 0, cancelled: false, records: [problem("refused", 21, 52), problem("waiting", 22, 3), problem("refused", 23, 41, { item: "Gauntlets of Might", character: "Corvin Ashbey", reason: "No character on the site has that name.", sender: "Mirela Stone" })] }])),
  "problems-waiting": problemsDemo(problemsView([{ id: "mc", name: "Molten Core", startsAt: 0, cancelled: false, records: [problem("waiting", 23, 31, { item: "Sabatons of Might", character: "Wren Caldwell" })] }])),
  "problems-own": (() => {
    const app = syncing({ kind: "refused", otherSite: 0, records: [{ seq: 0, id: "own", item: 19019, character: "Thessaly Ward", code: "x" }] }, [], 11).app;
    return { app: { ...app, problems: problemsView([{ id: "mc", name: "Molten Core", startsAt: 0, cancelled: false, records: [problem("refused", 21, 52), problem("refused", 23, 56, { item: "Bindings of the Windseeker", character: "Thessaly Ward", yours: true, sender: null })] }]) } };
  })(),
  "problems-unnamed": problemsDemo(problemsView([{ id: "mc", name: "Molten Core", startsAt: 0, cancelled: false, records: [problem("refused", 22, 40, { item: null, character: null, unnamed: true, reason: "An award this computer hasn’t seen. It clashes with an award the site already has.", sender: null }), problem("waiting", 23, 12, { item: null, character: null, unnamed: true, reason: "A void of an award this computer hasn’t seen." })] }])),
  "problems-stale": problemsDemo(problemsView([{ id: "mc", name: "Molten Core", startsAt: 0, cancelled: false, records: [problem("refused", 21, 52), problem("waiting", 22, 3), problem("refused", 23, 41, { item: "Gauntlets of Might", character: "Corvin Ashbey", reason: "No character on the site has that name.", sender: "Mirela Stone" })] }], true)),
  "problems-after": problemsDemo(problemsView([{ id: "mc", name: "Molten Core", startsAt: 0, endsAt: problemAt(1, 0) - 24 * 60 * 60, cancelled: false, records: [problem("refused", 8, 52), problem("waiting", 9, 3), problem("refused", 9, 41, { item: "Gauntlets of Might", character: "Corvin Ashbey", reason: "No character on the site has that name.", sender: "Mirela Stone" })] }])),
  "problems-full": problemsDemo(problemsView([
    { id: "mc", name: "Molten Core", startsAt: 0, cancelled: false, records: [
      problem("refused", 21, 52),
      problem("waiting", 22, 3),
      problem("refused", 22, 11, { item: "Medallion of Steadfast Might", character: "Percival Ashdown-Whitlock", reason: "That character belongs to a different member.", sender: "Mirela Stone" }),
      problem("waiting", 22, 24, { item: "Talisman of Ephemeral Power", character: "Hale Brennick" }),
      problem("refused", 22, 30, { item: "Mana Igniting Cord", character: "Nadia Orlov", reason: "That boss isn’t in this raid’s loot table.", sender: "Garrick Thorne" }),
      problem("refused", 22, 47, { item: "Core Hound Tooth", character: "Wren Caldwell", reason: "It was handed out by a character without officer access.", sender: "Oskar Lindqvist" }),
      problem("refused", 22, 55, { item: "Felheart Gloves", character: "Mirela Stone", reason: "It clashes with an award the site already has." }),
      problem("refused", 23, 2, { item: "Unknown item 21500", character: "Élise Marchand", reason: "The site couldn’t check the item yet.", yours: true, sender: null }),
      problem("waiting", 23, 16, { item: "Onslaught Girdle", character: "Aldric Vane" }),
      problem("refused", 23, 21, { item: "Band of Accuria", character: "Thessaly Ward", reason: "It was meant for the staging site.", sender: "Garrick Thorne" }),
      problem("refused", 23, 25, { item: "Robe of Volatile Power", character: "Hale Brennick", reason: "A practice award can’t go to the real site." }),
      problem("refused", 23, 29, { item: "Crimson Shocker", character: "Tobin Reyes", reason: "It names a different raid." }),
      problem("refused", 23, 34, { item: null, character: null, unnamed: true, reason: "An award this computer hasn’t seen.", sender: null }),
      problem("refused", 23, 41, { item: "Gauntlets of Might", character: "Corvin Ashbey", reason: "No character on the site has that name.", sender: "Mirela Stone" }),
    ] },
    { id: "bwl", name: "Blackwing Lair", startsAt: 0, cancelled: true, records: [problem("refused", 23, 44, { item: "Azuresong Mageblade", character: "Élise Marchand", reason: "The raid was cancelled." }), problem("refused", 23, 40, { item: "Bonereaver’s Edge", character: "Garrick Thorne", reason: "The raid was cancelled." })] },
  ]), true),
  ready: ready(),
  chosen: choosing({}),
  "chosen-live": choosing({}, true),
  "chosen-no-name": choosing({ chosenBy: null }),
  "not-loaded": choosing({ activeRaid: null }),
  "not-chosen": choosing({ activeBy: "none", activeRaid: null }),
  "not-guild-run": choosing({ activeBy: "off", activeRaid: null }),
  staging: {
    app: {
      ...written(
        { state: { kind: "inGame", raids: ["Practice: Ragefire Chasm"] }, changes: 1, first: true, problem: null },
        [
          { at: 0, tone: "ok", kind: "Reserves written", text: "for Practice: Ragefire Chasm. Type /reload in game." },
          { at: 0, tone: "ok", kind: "Connected", text: "to the staging site." },
        ],
        [2, 1],
        ["Practice: Ragefire Chasm"],
        19,
      ).app,
      staging: true,
    },
  },
  "key-replace": {
    app: { ...ready().app, setup: { key: { value: "", checking: false, back: true, replacing: true } } },
  },
  "key-staging": { app: { ...keyStep({ value: "", checking: false }).app, staging: true } },
  "key-staging-closed": {
    app: {
      ...keyStep({
        value: "",
        checking: false,
        error: "The staging site isn't open yet.",
        action: "Try again",
        stored: true,
      }).app,
      staging: true,
    },
  },
  "helper-update": helperUpdate({ phase: "available", version: "0.3.0" }),
  "helper-installing": helperUpdate({ phase: "installing", version: "0.3.0", percent: 45 }),
  "helper-update-failed": helperUpdate({ phase: "failed", version: "0.3.0", reason: "badSignature" }, [
    updateFailedEvent("badSignature", "0.2.1", 0),
  ]),
  "addon-update": addonUpdate({ phase: "available", version: "1.4.0", note: null }, "1.3.2"),
  "addon-installing": addonUpdate({ phase: "installing", version: "1.4.0", percent: 70 }, "1.3.2"),
  "addon-updated": addonUpdate({ phase: "updated", version: "1.4.0", note: "It loads the next time you type /reload or start the game." }, "1.4.0", addonUpdatedEvent("1.4.0", 0)),
  "addon-rolled-back": addonUpdate({ phase: "failed", version: "1.4.0", kept: "1.3.2" }, "1.3.2", addonFailedEvent("1.3.2", 0)),
  reload: written({ state: { kind: "reload", raids: both, changed: ["Molten Core"], reasons: [{ raid: "Molten Core", kind: "afterLock", count: 1 }] }, changes: 2, first: false, problem: null }, [
    { at: 0, tone: "warn", kind: "Reserves changed", text: "for Molten Core. Type /reload in game." },
    wrote,
    joined,
  ], [47, 12, 11]),
  settings: {
    view: "settings",
    app: {
      status: { tone: "ok", word: "Sending", title: "Everything’s working" },
      chain: working,
      activity: [],
      sentTonight: 0,
      gamePath: `${MAC}/_classic_`,
      helperVersion: "0.2.1",
      addonVersion: "1.3.2",
    },
  },
  offline: {
    app: {
      status: { tone: "stop", word: "Offline", title: "Offline: 4 awards waiting" },
      chain: {
        ...working,
        site: {
          tone: "stop",
          word: "Offline",
          detail: "Can’t reach the guild site",
          broken: true,
          message: {
            text: "They’ll send when you’re back online. Nothing is lost. The game still has its reserves.",
          },
        },
        awards: awards("Waiting", "stop", "Kept until they can send"),
      },
      activity: activity(14, [{ at: 0, tone: "stop", kind: "Offline", text: "4 awards are waiting to send." }]),
      sentTonight: 9,
    },
  },
  refused: syncing(
    { kind: "refused", otherSite: 0, records: [{ seq: 0, id: "a", item: 19019, character: "Thessaly Ward", code: "x" }] },
    [{ at: 0, tone: "stop", kind: "Refused", strong: "Bindings of the Windseeker", text: "to Thessaly Ward. Check it on the loot log." }],
    11,
  ),
  "refused-not-forever": syncing(
    { kind: "refused", otherSite: 0, records: [{ seq: 0, id: "a", item: 19019, character: "Thessaly Ward", code: "item-not-forever" }] },
    [{ at: 0, tone: "stop", kind: "Refused", strong: "Bindings of the Windseeker", text: "to Thessaly Ward. It’s not a WoW Forever item." }],
    11,
  ),
  "refused-lookup-failed": syncing(
    { kind: "refused", otherSite: 0, records: [{ seq: 0, id: "a", item: 19019, character: "Thessaly Ward", code: "item-lookup-failed" }] },
    [{ at: 0, tone: "stop", kind: "Not checked yet", strong: "Bindings of the Windseeker", text: "to Thessaly Ward. The site couldn’t check it yet. It will be sent again." }],
    11,
  ),
  revoked: syncing(
    { kind: "keyStopped" },
    [{ at: 0, tone: "stop", kind: "Key refused", text: "by the guild site. Awards are kept." }],
    6,
  ),
  "site-off": syncing(
    { kind: "siteOff" },
    [{ at: 0, tone: "stop", kind: "Switched off", text: "The guild site isn’t accepting the helper. Awards are kept." }],
    0,
  ),
  "queue-damaged": syncing(
    { kind: "queueDamaged", problem: "x" },
    [{ at: 0, tone: "stop", kind: "Stopped", text: "The waiting list is damaged. Nothing was deleted." }],
    7,
  ),
  // Connected, but the game folder step was left before a folder was saved.
  "folder-unsaved": {
    app: withFolder(
      {
        status: { tone: "ok", word: "Connected", title: "Connected to the guild site" },
        chain: {
          site: ok("Connected", "Connected as Aldric"),
          folder: { tone: "closed", word: "Not yet", detail: "Not set up yet" },
          addon: { tone: "closed", word: "Not yet", detail: "Not set up yet" },
          reserves: { tone: "closed", word: "Not yet", detail: "Waiting for the guild site" },
          awards: { tone: "closed", word: "Not yet", detail: "Waiting for the guild site" },
        },
        activity: [],
        sentTonight: 0,
        folder: { phase: "found", path: `${MAC}/_classic_` },
        helperVersion: "0.2.1",
      },
      () => {},
    ),
  },
  "folder-searching": folderStep({ phase: "searching" }),
  "folder-found": folderStep({ phase: "found", path: `${MAC}/_classic_` }),
  "folder-several": folderStep({
    phase: "several",
    selected: 0,
    installs: ["_classic_", "_classic_era_"].map((version) => ({
      gameFolder: WIN,
      version,
      versionFolder: `${WIN}\\${version}`,
      addonFolder: "",
    })),
  }),
  "folder-not-found": folderStep({
    phase: "notFound",
    message: "Couldn’t find World of Warcraft. Choose the folder it’s installed in.",
  }),
  "folder-not-game": folderStep({
    phase: "notGame",
    message: "That folder isn’t a World of Warcraft folder. Choose the folder named World of Warcraft.",
    path: "C:\\Users\\Élise Marchand\\Downloads",
  }),
  "folder-no-addon": folderStep({
    phase: "noAddon",
    message: "World of Warcraft is here, but the Bureaucracy Forever add-on isn’t installed.",
    path: `${WIN}\\_classic_`,
    versionFolders: [`${WIN}\\_classic_`],
  }),
  "folder-gone": folderStep({
    phase: "gone",
    message: "The game folder you chose before isn’t there any more. Choose it again.",
    path: WIN,
  }),
  "key-empty": keyStep({ value: "", checking: false }),
  "key-checking": keyStep({ value: KEY, checking: true }),
  "key-malformed": keyStep({
    value: "my key from the site",
    checking: false,
    error: "That doesn’t look like a helper key. Copy it again from the officer area.",
  }),
  "key-revoked": keyError("This key has been revoked or no longer works. Create a new key in the officer area."),
  "key-site-off": keyError("The guild site hasn’t switched the helper on yet. Try again later.", "Try again"),
  "key-unreachable": keyError("Couldn’t reach the guild site. Check your internet connection and try again.", "Try again"),
  "key-store-failed": keyError(
    "The helper couldn’t save your key in Keychain. Allow access when your Mac asks, then try again.",
    "Try again",
  ),
};

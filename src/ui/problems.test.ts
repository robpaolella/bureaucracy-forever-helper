// @vitest-environment happy-dom
import { describe, expect, it, vi } from "vitest";
import type { ProblemsView } from "../bridge";
import { mountApp, type AppState } from "./app";
import type { ChainState } from "./chain";
import { withProblems } from "./problems";

const chain = (): ChainState => ({
  site: { tone: "ok", word: "Connected", detail: "Connected as Aldric" },
  folder: { tone: "ok", word: "Found", detail: ".../World of Warcraft/_classic_" },
  addon: { tone: "ok", word: "Installed", detail: "Version 1.3.2" },
  reserves: { tone: "ok", word: "In the game", detail: "Next 12 hours" },
  awards: { tone: "ok", word: "Sending", detail: "Going to Molten Core" },
});
const base = (): AppState => ({
  status: { tone: "ok", word: "Sending", title: "Everything’s working" },
  chain: chain(),
  activity: [],
  sentTonight: 14,
});
const record = (at: number, over = {}) => ({
  id: String(at), kind: "refused" as const, at, item: "Striker’s Mark", character: "Bram Hollow", unnamed: false,
  reason: "It clashes with an award the site already has.", sender: "Isolde Fenn", yours: false, ...over,
});
const waiting = (at: number, over = {}) => ({
  id: String(at), kind: "waiting" as const, at, item: "Earthshaker", character: "Tobin Reyes", unnamed: false,
  reason: "until the award reaches the site.", sender: null, yours: false, ...over,
});
type ProblemsRaidInput = Omit<ProblemsView["raids"][number], "endsAt"> & { endsAt?: number };
const view = (raids: ProblemsRaidInput[], staleAt: number | null = null): ProblemsView => ({
  raids: raids.map((raid) => ({ ...raid, endsAt: raid.endsAt ?? 1_784_592_000 })),
  refusedCount: raids.flatMap((raid) => raid.records).filter((item) => item.kind === "refused").length,
  waitingCount: raids.flatMap((raid) => raid.records).filter((item) => item.kind === "waiting").length,
  checkedAt: 1_784_590_680,
  staleAt,
});

function draw(problems: ProblemsView) {
  const root = document.createElement("div");
  const openAll = vi.fn();
  const openLootLog = vi.fn();
  const state = withProblems(base(), problems, { openAll, openLootLog });
  mountApp(root, { getState: () => state, problemsActions: { openAll, openLootLog } });
  return { root, openAll, openLootLog };
}

describe("site problems in the Awards row", () => {
  it("turns only the Awards row amber for refusals and keeps the headline unchanged", () => {
    const { root } = draw(view([{ id: "mc", name: "Molten Core", startsAt: 0, cancelled: false, records: [record(1_784_590_100), waiting(1_784_590_200)] }]));
    expect(root.querySelector(".status")?.textContent).toContain("Everything’s working");
    const awards = root.querySelectorAll(".chain li")[4]!;
    expect(awards.querySelector(".pill")?.className).toBe("pill warn");
    expect(awards.querySelector(".pill")?.textContent).toBe("1 refused");
    expect(awards.textContent).toContain("Refused:");
    expect(awards.textContent).toContain("Waiting:");
  });

  it("is grey for waiting alone and leaves an empty view exactly as it was", () => {
    const onlyWaiting = draw(view([{ id: "mc", name: "Molten Core", startsAt: 0, cancelled: false, records: [waiting(1_784_590_200)] }]));
    expect(onlyWaiting.root.querySelectorAll(".chain li")[4]?.querySelector(".pill")?.className).toBe("pill closed");
    expect(onlyWaiting.root.querySelectorAll(".chain li")[4]?.textContent).toContain("1 waiting");

    const empty = draw(view([]));
    expect(empty.root.querySelectorAll(".chain li")[4]?.querySelector(".pill")?.textContent).toBe("Sending");
    expect(empty.root.textContent).not.toContain("Checked");
  });

  it("shows the newest two, opens the full screen, and returns to Status", () => {
    const { root, openAll } = draw(view([{ id: "mc", name: "Molten Core", startsAt: 0, cancelled: false, records: [record(1), waiting(3), record(2)] }]));
    const items = root.querySelectorAll(".chain li")[4]?.querySelectorAll(".acts li") ?? [];
    expect(items).toHaveLength(2);
    expect(items[0]?.querySelector("time")?.dateTime).toBe(new Date(3_000).toISOString());
    const seeAll = [...root.querySelectorAll<HTMLElement>("button, a")].find((control) => control.textContent === "See all 3")!;
    seeAll.click();
    expect(openAll).toHaveBeenCalledOnce();

    // The production action changes view; prove that screen separately with an action that does so.
    const state = withProblems(base(), view([{ id: "mc", name: "Molten Core", startsAt: 0, cancelled: false, records: [record(1), waiting(3), record(2)] }]), { openAll() {}, openLootLog() {} });
    const app = mountApp(root, { getState: () => state, problemsActions: { openAll() {}, openLootLog() {} } });
    app.show("problems");
    expect(root.querySelector("h1")?.textContent).toBe("Problems on the site");
    expect(root.textContent).toContain("Newest first");
    (root.querySelector(".back") as HTMLButtonElement).click();
    expect(root.querySelector("h1")?.textContent).toBe("Everything’s working");
  });

  it("keeps a stop state’s pill while showing a kept site list", () => {
    const state = base();
    state.chain.awards = { tone: "stop", word: "Waiting", detail: "Kept until they can send" };
    const result = withProblems(state, view([{ id: "mc", name: "Molten Core", startsAt: 0, cancelled: false, records: [waiting(1)] }]), { openAll() {}, openLootLog() {} });
    expect(result.chain.awards).toMatchObject({ tone: "stop", word: "Waiting" });
    expect(result.chain.awards.body?.[0]?.textContent).toContain("Waiting:");
  });

  it("keeps this helper's refusal and its one loot-log button before the site list", () => {
    const state = base();
    state.chain.awards = {
      tone: "warn", word: "1 refused", detail: "Others still sending", broken: true,
      message: { text: "Bindings of the Windseeker to Thessaly Ward wasn’t recorded. Check it on the loot log.", action: { label: "Open the loot log", variant: "secondary" } },
    };
    const problems = view([{ id: "mc", name: "Molten Core", startsAt: 0, cancelled: false, records: [record(2, { yours: true }), record(1)] }]);
    const result = withProblems(state, problems, { openAll() {}, openLootLog() {} });
    const root = document.createElement("div");
    mountApp(root, { getState: () => result, problemsActions: { openAll() {}, openLootLog() {} } });
    const awards = root.querySelectorAll(".chain li")[4]!;
    expect(awards.querySelector(".msg")?.textContent).toContain("Bindings of the Windseeker");
    expect(awards.querySelectorAll("button")).toHaveLength(1);
    expect(awards.textContent).toContain("· yours");
  });

  it("uses words, names, sender and local/guild time accessibly, including cancelled raids", () => {
    const { root } = draw(view([
      { id: "mc", name: "Molten Core", startsAt: 0, cancelled: false, records: [record(1_784_590_100, { yours: true, sender: null })] },
      { id: "bwl", name: "Blackwing Lair", startsAt: 0, cancelled: true, records: [waiting(1_784_590_200)] },
    ]));
    const state = withProblems(base(), view([
      { id: "mc", name: "Molten Core", startsAt: 0, cancelled: false, records: [record(1_784_590_100, { yours: true, sender: null })] },
      { id: "bwl", name: "Blackwing Lair", startsAt: 0, cancelled: true, records: [waiting(1_784_590_200)] },
    ]), { openAll() {}, openLootLog() {} });
    const app = mountApp(root, { getState: () => state, problemsActions: { openAll() {}, openLootLog() {} } });
    app.show("problems");
    expect(root.textContent).toContain("Blackwing Lair · cancelled");
    expect(root.textContent).toContain("· yours");
    const time = root.querySelector<HTMLTimeElement>(".acts time")!;
    expect(time.title).toMatch(/guild time$/);
    expect(time.getAttribute("aria-label")).toContain("guild time");
  });

  it("shows the last-night deadline from the raid end time", () => {
    const yesterday = Math.floor(Date.now() / 1000) - 24 * 60 * 60;
    const { root } = draw(view([{ id: "mc", name: "Molten Core", startsAt: 0, endsAt: yesterday, cancelled: false, records: [record(1)] }]));
    expect(root.textContent).toContain("Last night’s raid. Shown until");
    expect(root.textContent).toContain("12 hours after it ended.");
  });

  it("shows the approved stale note with the kept list time", () => {
    const { root } = draw(view([{ id: "mc", name: "Molten Core", startsAt: 0, cancelled: false, records: [record(1)] }], 1_784_590_520));
    expect(root.textContent).toContain("Couldn’t check again, so this is the list from");
    expect(root.textContent).toContain("The helper tries again every minute.");
  });
});

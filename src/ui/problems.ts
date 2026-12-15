// The site's refused and waiting records (#154). The Rust side supplies the plain-language
// reason and unnamed wording; this file gives them the approved Awards-row and full-screen layout.
import type { ProblemRecord, ProblemsRaidView, ProblemsView } from "../bridge";
import { formatTime, guildTime, zoneName } from "./activity";
import type { AppState } from "./app";
import type { ChainRow } from "./chain";
import { button, el, link, type Child } from "./components";

export interface ProblemsActions {
  openAll(): void;
  openLootLog(raid?: string): void;
}

export interface ProblemCounts {
  refused: number;
  waiting: number;
}

export const countProblems = (view: ProblemsView): ProblemCounts => ({
  refused: view.refusedCount,
  waiting: view.waitingCount,
});

const records = (view: ProblemsView): ProblemRecord[] => view.raids.flatMap((raid) => raid.records);
const newest = (items: readonly ProblemRecord[]) => [...items].sort((a, b) => b.at - a.at);
const countWords = ({ refused, waiting }: ProblemCounts) =>
  [refused ? `${refused} refused` : "", waiting ? `${waiting} waiting` : ""].filter(Boolean).join(" · ");

function problemTime(at: number): HTMLTimeElement {
  const when = at * 1000;
  const time = el("time", "tabular", [formatTime(when)]);
  time.dateTime = new Date(when).toISOString();
  time.tabIndex = 0;
  time.title = `${guildTime(when)} guild time`;
  time.setAttribute("aria-label", `${formatTime(when)} ${zoneName(when)}, ${guildTime(when)} guild time`);
  return time;
}

/** One record in the Activity-list pattern. Its wording is already supplied by Rust. */
export function problemLine(record: ProblemRecord): HTMLLIElement {
  const lead = record.kind === "refused" ? "Refused" : "Waiting";
  const what = el("span", "what", [el("span", `k k-${record.kind === "refused" ? "warn" : "closed"}`, [`${lead}:`])]);
  if (record.unnamed || record.kind === "waiting") {
    // Rust gives waiting records as one grammatical sentence (for example,
    // “A void of Earthshaker to …, until …”); don't duplicate its subject.
    what.append(` ${record.reason}`);
  } else {
    if (record.item) what.append(" ", el("b", undefined, [record.item]));
    if (record.character) what.append(` to ${record.character}`);
    if (record.reason) what.append(`. ${record.reason}`);
  }
  if (record.yours) what.append(" ", el("span", "meta", ["· yours"]));
  else if (record.sender) what.append(" ", el("span", "meta", [`· sent by ${record.sender}`]));
  return el("li", undefined, [problemTime(record.at), what]);
}

function problemList(items: readonly ProblemRecord[]): HTMLUListElement {
  return el("ul", "acts", newest(items).map(problemLine));
}

function afterRaidLine(view: ProblemsView): string | undefined {
  const now = new Date();
  const after = view.raids.find((raid) => raid.records.length > 0 && new Date(raid.endsAt * 1000).toDateString() !== now.toDateString());
  if (!after) return undefined;
  return `Last night’s raid. Shown until ${formatTime((after.endsAt + 12 * 60 * 60) * 1000)}, 12 hours after it ended.`;
}

function checkedLine(view: ProblemsView): string | undefined {
  const at = view.staleAt ?? view.checkedAt;
  if (at === null) return undefined;
  const time = formatTime(at * 1000);
  return view.staleAt !== null
    ? `Couldn’t check again, so this is the list from ${time}. The helper tries again every minute.`
    : `From every officer’s uploads. Checked ${time}.`;
}

/** Adds the quiet site-problems state to the Awards row, or leaves an empty view unchanged. */
export function withProblems(state: AppState, view: ProblemsView | undefined, actions: ProblemsActions): AppState {
  if (!view || records(view).length === 0 || state.setup) return state;
  const counts = countProblems(view);
  const ownRefusal = state.chain.awards.message;
  const stopped = state.chain.awards.tone === "stop";
  const row: ChainRow = {
    ...state.chain.awards,
    tone: stopped ? state.chain.awards.tone : counts.refused ? "warn" : "closed",
    word: stopped ? state.chain.awards.word : counts.refused ? `${counts.refused} refused` : `${counts.waiting} waiting`,
    broken: true,
    // A refusal from this helper keeps its existing explanation and loot-log button;
    // the site list follows it rather than replacing it or adding a second button.
    message: undefined,
    body: problemsInRow(view, actions, ownRefusal),
  };
  return { ...state, problems: view, chain: { ...state.chain, awards: row } };
}

function problemsInRow(view: ProblemsView, actions: ProblemsActions, ownRefusal?: ChainRow["message"]): Node[] {
  const all = newest(records(view));
  const firstRaid = view.raids.find((raid) => raid.records.length > 0);
  const body: Node[] = [];
  if (ownRefusal) {
    body.push(el("p", "small msg", [ownRefusal.text]));
    if (ownRefusal.action) {
      body.push(el("div", "row", [button({ label: ownRefusal.action.label, variant: ownRefusal.action.variant, small: true, onClick: ownRefusal.action.onClick })]));
    }
  }
  body.push(el("div", undefined, [problemList(all.slice(0, 2))]));
  const after = afterRaidLine(view);
  if (after) body.push(el("p", "caption", [after]));
  const checked = checkedLine(view);
  if (checked) body.push(el("p", "caption", [checked]));
  const controls: Child[] = [];
  if (view.refusedCount > 0 && !ownRefusal) controls.push(button({ label: "Open the loot log", variant: "secondary", small: true, onClick: () => actions.openLootLog(firstRaid?.id) }));
  controls.push(el("span", "spacer"));
  if (all.length > 2) controls.push(link({ label: `See all ${all.length}`, onClick: actions.openAll }));
  body.push(el("div", "row", controls));
  return body;
}

function group(raid: ProblemsRaidView, view: ProblemsView, multiple: boolean, actions: ProblemsActions): HTMLElement {
  const children: Child[] = [];
  if (multiple) {
    children.push(
      el("div", "sec-head", [
        el("h2", "th", [`${raid.name}${raid.cancelled ? " · cancelled" : ""}`]),
        el("span", "caption tabular", [countWords({
          refused: raid.records.filter((record) => record.kind === "refused").length,
          waiting: raid.records.filter((record) => record.kind === "waiting").length,
        })]),
      ]),
    );
  }
  children.push(problemList(raid.records));
  const after = afterRaidLine({ ...view, raids: [raid] });
  if (after) children.push(el("p", "caption", [after]));
  const checked = checkedLine(view);
  if (checked) children.push(el("p", "caption", [checked]));
  if (raid.records.some((record) => record.kind === "refused")) {
    children.push(el("div", "row problems-action", [button({ label: multiple ? `Open the loot log for ${raid.name}` : "Open the loot log", variant: "secondary", small: true, onClick: () => actions.openLootLog(raid.id) })]));
  }
  return el("section", "stack problems-group", children);
}

/** The approved full Problems on the site screen. */
export function problemsScreen(view: ProblemsView, actions: ProblemsActions): HTMLElement {
  const raids = view.raids.filter((raid) => raid.records.length > 0);
  const counts = countProblems(view);
  const children: Child[] = [
    el("div", "sec-head", [el("h1", "title-sm", ["Problems on the site"]), el("span", "caption tabular", [countWords(counts)])]),
    el("p", "caption", [`What the site refused or is holding for these raids, from every officer’s uploads. Newest first, ${zoneName(Date.now())}.`]),
  ];
  raids.forEach((raid, index) => {
    if (index > 0) children.push(el("hr", "divider"));
    children.push(group(raid, view, raids.length > 1, actions));
  });
  children.push(el("p", "caption", ["Refused records weren’t recorded; fix them on the loot log. Waiting records apply by themselves once their award reaches the site, usually when the officer who handed it out types /reload or logs out."]));
  return el("main", "win-body problems-screen", children);
}

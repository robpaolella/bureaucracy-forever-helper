// The activity log: today's events, newest first, at most the last 50 (design: "Today,
// newest first. The last 50 are kept."). Feature issues add events; the window lists them.
import type { ChatEvent, IgnoredReason, ReservesView } from "../bridge";
import { GUILD_TIMEZONE } from "../guild";
import type { Tone } from "./components";

export const ACTIVITY_KEEP = 50;
/** How many events the main screen shows before "See all". */
export const ACTIVITY_RECENT = 3;

export interface ActivityEvent {
  /** When it happened, in milliseconds since 1970 (Date.now()). */
  at: number;
  tone: Exclude<Tone, "closed">;
  /** The coloured lead-in, such as "Sent" or "Offline". */
  kind: string;
  /** Bold text after the lead-in, such as an item name. */
  strong?: string;
  text?: string;
  /** Muted trailing text, such as the boss. */
  meta?: string;
}

function sameDay(a: number, b: number): boolean {
  const x = new Date(a);
  const y = new Date(b);
  return (
    x.getFullYear() === y.getFullYear() && x.getMonth() === y.getMonth() && x.getDate() === y.getDate()
  );
}

/** Today's events and the last 50, newest first. */
export function visibleActivity(events: readonly ActivityEvent[], now: number): ActivityEvent[] {
  return events
    .filter((e) => sameDay(e.at, now))
    .sort((a, b) => b.at - a.at)
    .slice(0, ACTIVITY_KEEP);
}

/** `events` with `event` added: today's events, newest first, the last 50. */
export function addEvent(events: readonly ActivityEvent[], event: ActivityEvent, now: number): ActivityEvent[] {
  return visibleActivity([...events, event], now);
}

/** Names as the design writes them: "Molten Core and Blackwing Lair". */
export function nameList(names: readonly string[]): string {
  return new Intl.ListFormat("en", { style: "long", type: "conjunction" }).format(names);
}

/** The line for a reserves write the officer should hear about, or nothing for any other view. */
export function reservesEvent(view: ReservesView, at: number): ActivityEvent | undefined {
  const { state } = view;
  if (state.kind === "reload") {
    return { at, tone: "warn", kind: "Reserves changed", text: `for ${nameList(state.changed)}. Type /reload in game.` };
  }
  if (state.kind === "inGame" && view.first) {
    return { at, tone: "ok", kind: "Reserves written", text: `for ${nameList(state.raids)}. Type /reload in game.` };
  }
  return undefined;
}

const NOTHING_RECORDED = "Nothing was recorded from it.";

const IGNORED_TEXT: Record<IgnoredReason, string> = {
  newerVersion: "a loot line from a newer version. Update the helper to read it.",
  unknownRaid: `a loot line from a raid this helper doesn’t know yet. ${NOTHING_RECORDED}`,
  severalRaids: `a loot line that fits more than one raid this helper knows. ${NOTHING_RECORDED}`,
  unknownBoss: `a loot line for a boss not in this raid. ${NOTHING_RECORDED}`,
  severalBosses: `a loot line that fits more than one boss in its raid. ${NOTHING_RECORDED}`,
  garbled: `a loot line that was cut off or garbled. ${NOTHING_RECORDED}`,
  badKey: `a loot line whose award reference the helper couldn’t read. ${NOTHING_RECORDED}`,
  badItem: `a loot line whose item the helper couldn’t read. ${NOTHING_RECORDED}`,
  badRoll: `a loot line with a roll outside 1 to 100. ${NOTHING_RECORDED}`,
  badMethod: `a loot line with a way of awarding the item the helper doesn’t know. ${NOTHING_RECORDED}`,
  badWinner: `a loot line with a missing or unexpected winner. ${NOTHING_RECORDED}`,
  practiceMismatch: `a loot line only half marked as practice. ${NOTHING_RECORDED}`,
  noSender: `a loot line with no name for who posted it. ${NOTHING_RECORDED}`,
  badTime: `a loot line with a time the helper couldn’t read. ${NOTHING_RECORDED}`,
};

/** The line for a chat log event: sent awards and replacements, and ignored lines. An undo has none. */
export function chatEvent(event: ChatEvent, at: number): ActivityEvent | undefined {
  if (event.kind === "ignored") return { at, tone: "warn", kind: "Ignored", text: IGNORED_TEXT[event.reason] };
  if (event.kind === "itemName" || event.line === "undo") return undefined;
  return {
    at,
    tone: "ok",
    kind: "Sent",
    strong: event.itemName ?? "An item",
    text: event.character ? `to ${event.character}` : undefined,
    meta: event.boss ?? undefined,
  };
}

export interface ActivityLog {
  add(event: ActivityEvent): void;
  list(): ActivityEvent[];
}

export function createActivityLog(now: () => number = Date.now): ActivityLog {
  let events: ActivityEvent[] = [];
  return {
    add(event) {
      events = visibleActivity([...events, event], now());
    },
    list() {
      events = visibleActivity(events, now());
      return events;
    },
  };
}

/** Whether the main screen offers "See all": only when there is more than it shows. */
export function showSeeAll(count: number): boolean {
  return count > ACTIVITY_RECENT;
}

/** A time such as "11:58 PM", in the officer's own zone unless `timeZone` is given. */
export function formatTime(at: number, timeZone?: string): string {
  return new Date(at).toLocaleTimeString("en-US", { hour: "numeric", minute: "2-digit", timeZone });
}

/** The time in the guild's zone, such as "7:00 PM". */
export function guildTime(at: number): string {
  return formatTime(at, GUILD_TIMEZONE);
}

/** The officer's time zone, such as "CDT". */
export function zoneName(at: number): string {
  const part = new Intl.DateTimeFormat("en-US", { timeZoneName: "short" })
    .formatToParts(new Date(at))
    .find((p) => p.type === "timeZoneName");
  return part?.value ?? "";
}

/** When a raid starts: the officer's weekday, time and zone, with the guild's time for hover and screen readers. */
export interface RaidStart {
  /** Such as "Tue 9:00 PM CDT". */
  local: string;
  /** Such as "7:00 PM guild time". */
  guild: string;
  /** What a screen reader says: both, in one line. */
  label: string;
}

/** `startsAt` is Unix seconds, as the raids list carries it. */
export function raidStart(startsAt: number): RaidStart {
  const at = startsAt * 1000;
  const day = new Date(at).toLocaleDateString("en-US", { weekday: "short" });
  const local = `${day} ${formatTime(at)} ${zoneName(at)}`.trim();
  const guild = `${guildTime(at)} guild time`;
  return { local, guild, label: `${local}, ${guild}` };
}

import { fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import Editor from "./+page.svelte";

vi.mock("@tauri-apps/api/core", () => ({
  convertFileSrc: () => "/clip.mp4",
  invoke: async (/** @type {string} */ command) => {
    if (command === "get_settings") return {};
    if (command === "probe_clip") return { duration: 60, width: 1280, height: 720, fps: 30 };
  },
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => {} }));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }),
}));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({}) }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: async () => "C:/clips/clip.mp4" }));

beforeEach(() => {
  localStorage.removeItem("klipt:volume");
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    unobserve() {}
    disconnect() {}
  });
});
afterEach(() => {
  localStorage.removeItem("klipt:volume");
  vi.unstubAllGlobals();
});

async function openClip() {
  const { container, unmount } = render(Editor);
  await fireEvent.click(screen.getByRole("button", { name: "Open file" }));
  const track = await screen.findByRole("slider", { name: "Trim timeline" });
  vi.spyOn(track, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 600, 40));
  const start = screen.getByRole("slider", { name: "In point" });
  const end = screen.getByRole("slider", { name: "Out point" });
  const region = track.querySelector(".region");
  const video = container.querySelector("video");
  if (!region || !video) throw new Error("Expected a video preview and its Region");
  return { track, start, end, region, video, unmount };
}

/** @param {Element} target @param {"down" | "move" | "up"} phase @param {number} clientX */
function pointer(target, phase, clientX) {
  const event = new MouseEvent(`pointer${phase}`, { bubbles: true, clientX });
  return fireEvent(target, Object.assign(event, { pointerId: 1 }));
}

/** @param {Element} target @param {number} from @param {number} to */
async function drag(target, from, to) {
  await pointer(target, "down", from);
  await pointer(target, "move", to);
  await pointer(target, "up", to);
}

/** @param {Element} slider */
const time = (slider) => Number(slider.getAttribute("aria-valuenow"));

it("resizes independently, slides without growing, reverses from the boundary and still seeks outside", async () => {
  const { track, start, end, region, video } = await openClip();
  await drag(start, 0, 120);
  expect([time(start), time(end)]).toEqual([12, 60]);
  await drag(end, 600, 360);
  expect([time(start), time(end)]).toEqual([12, 36]);

  await pointer(region, "down", 240);
  await pointer(region, "move", 590);
  expect([time(start), time(end), video.currentTime]).toEqual([36, 60, 36]);
  await pointer(region, "move", 180);
  await pointer(region, "up", 180);
  expect([time(start), time(end), video.currentTime]).toEqual([6, 30, 6]);

  await pointer(track, "down", 480);
  await pointer(track, "up", 480);
  expect([time(start), time(end), time(track), video.currentTime]).toEqual([6, 30, 48, 48]);
});

it("sweeps a new Region even when media metadata gives a slightly longer duration than the probe", async () => {
  const { start, end, region, video } = await openClip();
  Object.defineProperty(video, "duration", { value: 60.02 });
  await fireEvent.loadedMetadata(video);
  await drag(region, 300, 150);
  expect(time(start)).toBeCloseTo(15.005, 4);
  expect(time(end)).toBeCloseTo(30.01, 4);
  expect(video.currentTime).toBe(time(start));
});

it("adjusts, clamps and remembers preview volume when wheeling over the Clip", async () => {
  const { video, unmount } = await openClip();
  const slider = screen.getByRole("slider", { name: "Preview volume" });
  expect(await fireEvent.wheel(video, { deltaY: 100 })).toBe(false);
  expect(video.volume).toBeCloseTo(0.96);
  expect(slider).toHaveValue("0.96");

  await fireEvent.wheel(video, { deltaY: 3000 });
  expect(video.volume).toBe(0);
  expect(video.muted).toBe(true);
  await fireEvent.wheel(video, { deltaMode: WheelEvent.DOM_DELTA_LINE, deltaY: -3 });
  expect(video.volume).toBeCloseTo(0.04);
  expect(video.muted).toBe(false);

  unmount();
  const reopened = await openClip();
  expect(reopened.video.volume).toBeCloseTo(0.04);
  await fireEvent.wheel(reopened.video, { deltaMode: WheelEvent.DOM_DELTA_PAGE, deltaY: -30 });
  expect(reopened.video.volume).toBe(1);
});

it("leaves Timeline scrolling, horizontal gestures, and zoom gestures alone", async () => {
  const { track, video } = await openClip();
  expect(await fireEvent.wheel(track, { deltaY: 100 })).toBe(true);
  expect(await fireEvent.wheel(video, { deltaX: 100, deltaY: 10 })).toBe(true);
  expect(await fireEvent.wheel(video, { ctrlKey: true, deltaY: 100 })).toBe(true);
  expect(await fireEvent.wheel(video, { shiftKey: true, deltaY: 100 })).toBe(true);
  expect(video.volume).toBe(1);
});

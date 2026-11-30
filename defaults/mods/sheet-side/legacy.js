import { appHome, readTextFile } from "herdr";

const MARKER = "default-import.v1";
export const legacyImported = () => localStorage.getItem(MARKER) != null;
export const record = value => Boolean(value) && typeof value === "object" && !Array.isArray(value);

export async function importLegacy(source, convert) {
  let marked = false;
  try {
    if (!legacyImported()) {
      const raw = await readTextFile(`${appHome()}/data/${source}/store.json`);
      if (!legacyImported()) {
        const store = raw === null ? {} : JSON.parse(raw);
        if (!record(store)) throw new Error("Expected a storage object");
        const entries = convert(store);
        for (const [key, value] of Object.entries(entries)) {
          if (value !== undefined && localStorage.getItem(key) == null) {
            localStorage.setItem(key, JSON.stringify(value));
          }
        }
        localStorage.setItem(MARKER, "true");
        marked = true;
      }
    }
    await localStorage.flush();
    return true;
  } catch (error) {
    if (marked) localStorage.removeItem(MARKER);
    console.error(`Could not import saved ${source} state: ${error}`);
    return false;
  }
}

export function readLegacy(store, key, valid) {
  if (!Object.hasOwn(store, key)) return undefined;
  if (typeof store[key] !== "string") throw new Error(`Invalid ${key}`);
  const value = JSON.parse(store[key]);
  if (!valid(value)) throw new Error(`Invalid ${key}`);
  return value;
}

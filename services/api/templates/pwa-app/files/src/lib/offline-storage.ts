/**
 * Simple offline-first key-value storage using IndexedDB.
 * Uses idb-keyval for a zero-config IndexedDB wrapper.
 *
 * Usage:
 *   import { offlineStore } from "@/lib/offline-storage";
 *   await offlineStore.set("todos", myTodos);
 *   const todos = await offlineStore.get<Todo[]>("todos");
 */
import { get, set, del, keys, clear } from "idb-keyval";

export const offlineStore = {
  get: <T>(key: string) => get<T>(key),
  set: <T>(key: string, value: T) => set(key, value),
  delete: (key: string) => del(key),
  keys: () => keys(),
  clear: () => clear(),
};

import { openDB, type DBSchema, type IDBPDatabase } from "idb";

export interface PendingActivityRecord {
  activityId: string;
  documentId: string;
  localDate: string;
  activeSeconds: number;
  wordsWritten: number;
  createdAt: number;
}

interface WriterActivityDB extends DBSchema {
  pendingActivity: {
    key: string;
    value: PendingActivityRecord;
  };
}

export interface PendingActivityStore {
  put(record: PendingActivityRecord): Promise<void>;
  all(): Promise<PendingActivityRecord[]>;
  delete(activityId: string): Promise<void>;
}

function idbPendingStore(
  db: Promise<IDBPDatabase<WriterActivityDB>>,
): PendingActivityStore {
  return {
    async put(record) {
      await (await db).put("pendingActivity", record);
    },
    async all() {
      return (await db).getAll("pendingActivity");
    },
    async delete(activityId) {
      await (await db).delete("pendingActivity", activityId);
    },
  };
}

export function memoryPendingActivityStore(): PendingActivityStore {
  const records = new Map<string, PendingActivityRecord>();
  return {
    put(record) {
      records.set(record.activityId, { ...record });
      return Promise.resolve();
    },
    all() {
      return Promise.resolve(
        [...records.values()].sort((a, b) => a.createdAt - b.createdAt),
      );
    },
    delete(activityId) {
      records.delete(activityId);
      return Promise.resolve();
    },
  };
}

export function openPendingActivityStore(): PendingActivityStore {
  if (typeof indexedDB === "undefined") return memoryPendingActivityStore();
  const fallback = memoryPendingActivityStore();
  let store: PendingActivityStore = fallback;
  const ready = openDB<WriterActivityDB>("writer-activity", 1, {
    upgrade(database) {
      database.createObjectStore("pendingActivity", {
        keyPath: "activityId",
      });
    },
  }).then(
    (db) => {
      store = idbPendingStore(Promise.resolve(db));
    },
    () => {},
  );
  return {
    put: (record) => ready.then(() => store.put(record)),
    all: () => ready.then(() => store.all()),
    delete: (activityId) => ready.then(() => store.delete(activityId)),
  };
}

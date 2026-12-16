import { Database } from "bun:sqlite";
import { join } from "node:path";
import { mkdirSync } from "node:fs";
import type { AccountChoice, Attachment, ChatMessage, Profile, Snapshot, Strategy } from "./types";

export type DataFile = { name: string; mime: string; data: Buffer };
export type Link = { profile: string; session: string };
export type Preferences = { strategy: Strategy; selected: string };

export class Store {
  private db: Database;
  private readonly openedAt = Date.now();

  constructor(root: string) {
    mkdirSync(root, { recursive: true, mode: 0o700 });
    this.db = new Database(join(root, "chats.sqlite"), { create: true, strict: true });
    this.db.exec(`
      PRAGMA foreign_keys = ON;
      PRAGMA secure_delete = ON;
      CREATE TABLE IF NOT EXISTS preferences (id INTEGER PRIMARY KEY, strategy TEXT, selected TEXT);
      INSERT OR IGNORE INTO preferences VALUES (1, 'roundRobin', '');
      CREATE TABLE IF NOT EXISTS profiles (
        id TEXT PRIMARY KEY, enabled INTEGER DEFAULT 1, remaining REAL, checked INTEGER DEFAULT 0
      );
      CREATE TABLE IF NOT EXISTS threads (id TEXT PRIMARY KEY, title TEXT, updated INTEGER);
      CREATE TABLE IF NOT EXISTS thread_models (
        thread TEXT PRIMARY KEY REFERENCES threads ON DELETE CASCADE, model TEXT NOT NULL
      );
      CREATE TABLE IF NOT EXISTS links (
        thread TEXT REFERENCES threads ON DELETE CASCADE, profile TEXT, session TEXT PRIMARY KEY
      );
      CREATE TABLE IF NOT EXISTS messages (
        id TEXT PRIMARY KEY, thread TEXT REFERENCES threads ON DELETE CASCADE,
        role TEXT, text TEXT, at INTEGER, profile TEXT, note TEXT DEFAULT ''
      );
      CREATE INDEX IF NOT EXISTS by_thread ON messages(thread);
      CREATE TABLE IF NOT EXISTS files (
        id TEXT PRIMARY KEY, message TEXT REFERENCES messages ON DELETE CASCADE,
        name TEXT, mime TEXT, data BLOB
      );
      CREATE INDEX IF NOT EXISTS by_message ON files(message);
      CREATE TABLE IF NOT EXISTS events (
        id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER, event TEXT,
        thread TEXT REFERENCES threads ON DELETE CASCADE
      );
      UPDATE messages SET note = '上次回复意外中断' WHERE note = '生成中';
    `);
  }

  close() { this.db.close(); }

  log(event: string, thread: string | null = null) {
    this.db.run("INSERT INTO events(at,event,thread) VALUES (?,?,?)", [Date.now(), event, thread]);
    this.db.run("DELETE FROM events WHERE id <= (SELECT max(id) FROM events) - 1000");
  }
  logs() {
    return this.db.query("SELECT * FROM events ORDER BY id DESC LIMIT 200").all() as Snapshot["logs"];
  }
  clearLogs(id?: number) {
    if (id === undefined) this.db.run("DELETE FROM events");
    else this.db.run("DELETE FROM events WHERE id=?", [id]);
  }

  preferences() {
    return this.db.query("SELECT strategy,selected FROM preferences WHERE id=1").get() as Preferences;
  }
  configure(strategy: Strategy, selected: string) {
    this.db.run("UPDATE preferences SET strategy=?, selected=? WHERE id=1", [strategy, selected]);
  }
  // The desktop allowlist is authoritative. Old login profiles, removed IDs and
  // account labels are never loaded from disk to populate the picker.
  profiles(accounts: AccountChoice[]): Profile[] {
    const query = this.db.query("SELECT enabled,remaining,checked FROM profiles WHERE id=?");
    return accounts.map(account => {
      const row = query.get(account.id) as Pick<Profile, "enabled" | "remaining" | "checked"> | null;
      const newer = row && row.checked > account.checked;
      const enabled = row ? !!row.enabled : true;
      if (!newer) return { ...account, enabled };
      // Older builds cached a failed account check as an unknown quota. Use
      // the desktop value for selection only and recheck before sending.
      if (row.remaining === null && row.checked < this.openedAt && account.remaining !== null) {
        return { ...account, enabled, checked: 0 };
      }
      return { ...account, enabled, remaining: row.remaining, checked: row.checked };
    });
  }
  model(thread: string) {
    const row = this.db.query("SELECT model FROM thread_models WHERE thread=?").get(thread) as {model: string} | null;
    return row?.model ?? "";
  }
  setModel(thread: string, model: string) {
    this.db.run("INSERT OR REPLACE INTO thread_models VALUES (?,?)", [thread, model]);
  }
  enable(id: string, enabled: boolean) {
    this.db.run("INSERT INTO profiles(id,enabled) VALUES (?,?) ON CONFLICT(id) DO UPDATE SET enabled=excluded.enabled",
      [id, Number(enabled)]);
  }
  quota(id: string, value: number | null) {
    this.db.run(`INSERT INTO profiles(id,remaining,checked) VALUES (?,?,?) ON CONFLICT(id)
      DO UPDATE SET remaining=excluded.remaining, checked=excluded.checked`, [id, value, Date.now()]);
  }

  threads() {
    return this.db.query("SELECT * FROM threads ORDER BY updated DESC, rowid DESC").all() as Snapshot["threads"];
  }
  deleteThread(id: string) { this.db.run("DELETE FROM threads WHERE id=?", [id]); }
  rename(id: string, title: string) { this.db.run("UPDATE threads SET title=? WHERE id=?", [title, id]); }
  links(thread: string) {
    return this.db.query("SELECT profile,session FROM links WHERE thread=? ORDER BY rowid DESC")
      .all(thread) as Link[];
  }
  link(thread: string, profile: string, session: string) {
    this.db.run("INSERT INTO links VALUES (?,?,?)", [thread, profile, session]);
  }
  messages(thread: string): ChatMessage[] {
    const rows = this.db.query("SELECT id,role,text,at,profile,note FROM messages WHERE thread=? ORDER BY rowid")
      .all(thread) as ChatMessage[];
    if (!rows.length) return rows;
    // Streaming refreshes the whole thread. Fetch file metadata once per snapshot.
    const files = this.db.query(`SELECT f.message,f.id,f.name,f.mime,length(f.data) AS size
      FROM messages m JOIN files f ON f.message=m.id
      WHERE m.thread=? ORDER BY m.rowid,f.rowid`).all(thread) as (Attachment & { message: string })[];
    const byId = new Map<string, Attachment[]>();
    for (const row of rows) {
      row.files = [];
      byId.set(row.id, row.files);
    }
    for (const { message, ...file } of files) byId.get(message)?.push(file);
    return rows;
  }

  begin(thread: string, text: string, files: DataFile[], draw: boolean) {
    const user = crypto.randomUUID(), bot = crypto.randomUUID();
    const at = Date.now();
    const title = (text || files[0]?.name || "新会话").replace(/\s+/g, " ").slice(0, 55);
    this.db.transaction(() => {
      this.db.run("INSERT INTO threads VALUES (?,?,?) ON CONFLICT(id) DO UPDATE SET updated=excluded.updated",
        [thread, title, at]);
      this.db.run("INSERT INTO messages VALUES (?,?,?,?,?,?,?)", [user, thread, "user", text, at, "", draw ? "ImageGen" : ""]);
      this.db.run("INSERT INTO messages VALUES (?,?,?,?,?,?,?)", [bot, thread, "assistant", "", at, "", "生成中"]);
      for (const file of files) this.attach(user, file);
    })();
    return bot;
  }
  reply(id: string, text: string, profile: string, note = "生成中") {
    this.db.run("UPDATE messages SET text=?,profile=?,note=? WHERE id=?", [text, profile, note, id]);
  }
  attach(message: string, file: DataFile) {
    this.db.run("INSERT INTO files VALUES (?,?,?,?,?)", [crypto.randomUUID(), message, file.name, file.mime, file.data]);
  }
  file(id: string) {
    return this.db.query("SELECT name,mime,data FROM files WHERE id=?").get(id) as DataFile | null;
  }
}

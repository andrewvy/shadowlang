// @ts-check
// VS Code client for the Shadowlang language server (`shadow lsp`).
//
// The server answers everything from the store. This file only wires it into
// the editor:
//   - a file system for shadow:// so each definition opens as its own document,
//     and saving it is a hash-guarded patch
//   - workbench files (*.shd on disk): on save, the changed definitions become
//     one patch and the //@ marker lines move to the new versions
//   - one search box (Shadow: Find code) for names, types, effects and routes
//   - a codebase tree and a "requests" tree that starts from what ran in prod

"use strict";

const vscode = require("vscode");
const path = require("node:path");
const fs = require("node:fs");
const os = require("node:os");
const { execFile, spawnSync } = require("node:child_process");
const { LanguageClient, TransportKind } = require("vscode-languageclient/node");

/** @type {import("vscode-languageclient/node").LanguageClient | undefined} */
let client;
/** @type {vscode.LogOutputChannel} */
let output;
/** How to run `shadow` itself. @type {{command: string, env: NodeJS.ProcessEnv} | undefined} */
let shadow;

// ---------- configuration ----------

function cfg() {
  return vscode.workspace.getConfiguration("shadowlang");
}

function firstFolder() {
  return vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
}

function shadowHome() {
  const set = cfg().get("home", "");
  if (set) return set;
  const folder = firstFolder();
  if (folder && fs.existsSync(path.join(folder, ".shadow"))) return path.join(folder, ".shadow");
  return process.env.SHADOW_HOME || (folder ? path.join(folder, ".shadow") : path.join(os.homedir(), ".shadow"));
}

/**
 * The shadow binary: shadowlang.path, else one built in a workspace folder that is the shadowlang
 * repo or in the repo this extension sits in (rust/target/release, then debug), else `shadow` on the PATH.
 * @param {vscode.ExtensionContext} context
 */
function shadowPath(context) {
  const set = cfg().get("path", "");
  if (set) return set;
  const exe = process.platform === "win32" ? "shadow.exe" : "shadow";
  const roots = [...(vscode.workspace.workspaceFolders ?? []).map((f) => f.uri.fsPath), path.resolve(context.extensionPath, "..", "..")];
  for (const root of roots) {
    for (const profile of ["release", "debug"]) {
      const p = path.join(root, "rust", "target", profile, exe);
      if (fs.existsSync(p)) return p;
    }
  }
  return "shadow";
}

function identity() {
  return cfg().get("identity", "") || process.env.SHADOW_AS || `human:${os.userInfo().username.toLowerCase()}`;
}

/** The branch you browse: the one the setting names, else the one the project's folder is on. */
function branch() {
  return cfg().get("branch", "") || folderBranch();
}

/** What `shadow switch` notes. */
function folderBranch() {
  try {
    return JSON.parse(fs.readFileSync(path.join(shadowHome(), "config.json"), "utf8")).branch || "main";
  } catch {
    return "main";
  }
}

/** The environment you are looking at: scopes routes and requests, and is the default for promote, rollback and serve. Empty: all. */
function environment() {
  return cfg().get("environment", "");
}

// ---------- shadow:// URIs (the server parses the same shape) ----------

/** @param {string} b @param {string} name */
function defUri(b, name) {
  return vscode.Uri.from({ scheme: "shadow", authority: b, path: "/" + name.split(".").join("/") + ".shd" });
}

/** @param {string} hash @param {string} name */
function versionUri(hash, name) {
  return vscode.Uri.from({ scheme: "shadow", authority: "~def", path: `/${hash}/${name.split(".").join("/")}.shd` });
}

/** @param {vscode.Uri} uri */
function isReadonlyUri(uri) {
  return uri.authority === "~ns" || uri.authority === "~def";
}

/** @param {string} method @param {any} params */
async function req(method, params) {
  if (!running()) throw new Error("the Shadowlang language server is not running. See View > Output > Shadowlang, then run Shadow: Restart the language server.");
  return /** @type {import("vscode-languageclient/node").LanguageClient} */ (client).sendRequest(method, params);
}

function running() {
  return !!client && client.isRunning();
}

// ---------- a file system over the store ----------

class ShadowFs {
  constructor() {
    /** @type {vscode.EventEmitter<vscode.FileChangeEvent[]>} */
    this.emitter = new vscode.EventEmitter();
    this.onDidChangeFile = this.emitter.event;
  }
  watch() {
    return new vscode.Disposable(() => {});
  }
  /** @param {vscode.Uri} uri @returns {Promise<vscode.FileStat>} */
  async stat(uri) {
    if (!uri.path.endsWith(".shd")) return { type: vscode.FileType.Directory, ctime: 0, mtime: 0, size: 0 };
    try {
      const r = await req("shadow/read", { uri: uri.toString() });
      return {
        type: vscode.FileType.File,
        ctime: 0,
        mtime: hashCode(r.text),
        size: Buffer.byteLength(r.text),
        permissions: r.readonly ? vscode.FilePermission.Readonly : undefined,
      };
    } catch (e) {
      throw vscode.FileSystemError.FileNotFound(uri);
    }
  }
  /** @param {vscode.Uri} uri @returns {Promise<[string, vscode.FileType][]>} */
  async readDirectory(uri) {
    /** @type {{name: string, type: "file" | "dir"}[]} */
    const entries = await req("shadow/list", { uri: uri.toString() });
    return entries.map((e) => [e.name, e.type === "dir" ? vscode.FileType.Directory : vscode.FileType.File]);
  }
  /** @param {vscode.Uri} uri */
  async readFile(uri) {
    try {
      const r = await req("shadow/read", { uri: uri.toString() });
      return Buffer.from(r.text, "utf8");
    } catch (e) {
      throw vscode.FileSystemError.FileNotFound(uri);
    }
  }
  /** @param {vscode.Uri} uri @param {Uint8Array} content */
  async writeFile(uri, content) {
    if (isReadonlyUri(uri)) throw vscode.FileSystemError.NoPermissions("this is a read-only view of an older version");
    const r = await req("shadow/save", { uri: uri.toString(), text: Buffer.from(content).toString("utf8") });
    report(r);
    if (r.status !== "saved" && r.status !== "noop") {
      // Refusing the write keeps the editor dirty: your text stays as a draft.
      throw vscode.FileSystemError.NoPermissions(r.message);
    }
    setTimeout(() => this.emitter.fire([{ type: vscode.FileChangeType.Changed, uri }]), 50);
  }
  createDirectory() {
    throw vscode.FileSystemError.NoPermissions("namespaces are made by naming definitions");
  }
  delete() {
    throw vscode.FileSystemError.NoPermissions("delete with `shadow delete <name>`");
  }
  rename() {
    throw vscode.FileSystemError.NoPermissions("rename the definition in its text and save, or use `shadow rename`");
  }
}

/** @param {string} s */
function hashCode(s) {
  let h = 0;
  for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) | 0;
  return Math.abs(h);
}

/** @param {{status: string, message: string}} r */
function report(r) {
  if (r.status === "saved") vscode.window.setStatusBarMessage(`$(check) ${r.message.split("\n")[0]}`, 6000);
  else if (r.status === "noop") vscode.window.setStatusBarMessage(`Shadow: ${r.message}`, 4000);
  else if (r.status === "draft") vscode.window.showWarningMessage(`Shadow: ${r.message}`);
  else vscode.window.showErrorMessage(`Shadow: ${r.message}`);
  if (r.message.includes("\n")) output.appendLine(r.message);
}

// ---------- workbench files on disk ----------

/** @param {vscode.TextDocumentWillSaveEvent} e */
function onWillSave(e) {
  const doc = e.document;
  if (doc.languageId !== "shadowlang" || doc.uri.scheme !== "file" || !running()) return;
  e.waitUntil(
    (async () => {
      const r = await req("shadow/save", { uri: doc.uri.toString(), text: doc.getText() });
      report(r);
      if (r.status !== "saved") return [];
      /** @type {vscode.TextEdit[]} */
      const edits = [];
      for (const m of r.markers) {
        if (m.line >= 0) edits.push(vscode.TextEdit.replace(doc.lineAt(m.line).range, m.text));
        else edits.push(vscode.TextEdit.insert(new vscode.Position(m.insertBefore, 0), m.text + "\n"));
      }
      return edits;
    })(),
  );
}

/** @param {{text: string, suggestedName: string}} wb */
async function openWorkbench(wb) {
  const folder = firstFolder();
  const dir = folder ? path.join(folder, cfg().get("workbenchDir", ".shadow/work")) : path.join(os.tmpdir(), "shadow-work");
  fs.mkdirSync(dir, { recursive: true });
  let file = path.join(dir, wb.suggestedName.replace(/[\\/:*?"<>|]/g, "-"));
  for (let i = 2; fs.existsSync(file); i++) file = file.replace(/(-\d+)?\.shd$/, `-${i}.shd`);
  fs.writeFileSync(file, wb.text);
  const doc = await vscode.workspace.openTextDocument(file);
  await vscode.window.showTextDocument(doc);
}

// ---------- the one search box ----------

/** @typedef {vscode.QuickPickItem & {uri?: string, range?: any, name?: string}} FindItem */

async function findCode() {
  /** @type {vscode.QuickPick<FindItem>} */
  const qp = vscode.window.createQuickPick();
  qp.placeholder = 'A name, ": Text -> Option<Note>" (by type), "!Net" (by effect), or "GET /notes/42" (by route)';
  qp.matchOnDescription = true;
  qp.buttons = [{ iconPath: new vscode.ThemeIcon("files"), tooltip: "Open everything found in one workbench" }];
  /** @type {ReturnType<typeof setTimeout> | undefined} */
  let timer;
  let seq = 0;
  qp.onDidChangeValue((value) => {
    clearTimeout(timer);
    timer = setTimeout(async () => {
      const mine = ++seq;
      if (!value.trim()) return void (qp.items = []);
      qp.busy = true;
      try {
        const r = await req("shadow/find", { query: value, branch: branch() });
        if (mine !== seq) return;
        qp.items = r.items.map((/** @type {any} */ i) => ({
          label: i.builtin ? `$(symbol-method) ${i.label}` : r.kind === "route" ? `$(globe) ${i.label}` : i.kind === 6 ? `$(beaker) ${i.label}` : `$(symbol-function) ${i.label}`,
          description: i.description,
          detail: i.reaches ? `reaches ${i.reaches.join(", ")}` : i.builtin ? "builtin" : undefined,
          uri: i.uri,
          range: i.range,
          name: i.name,
          alwaysShow: true,
        }));
        qp.title = undefined;
      } catch (e) {
        if (mine === seq) {
          qp.items = [];
          qp.title = /** @type {Error} */ (e).message;
        }
      } finally {
        if (mine === seq) qp.busy = false;
      }
    }, 120);
  });
  qp.onDidAccept(async () => {
    const item = qp.selectedItems[0];
    if (!item?.uri) return;
    qp.hide();
    await openAt(vscode.Uri.parse(item.uri), item.range);
  });
  qp.onDidTriggerButton(async () => {
    const value = qp.value;
    qp.hide();
    if (value.trim()) await openWorkbench(await req("shadow/workbench", { query: value, branch: branch() }));
  });
  qp.onDidHide(() => qp.dispose());
  qp.show();
}

/** @param {vscode.Uri} uri @param {any} [range] */
async function openAt(uri, range) {
  const doc = await vscode.workspace.openTextDocument(uri);
  const editor = await vscode.window.showTextDocument(doc, { preview: true });
  if (range) {
    const r = new vscode.Range(range.start.line, range.start.character, range.end.line, range.end.character);
    editor.selection = new vscode.Selection(r.start, r.end);
    editor.revealRange(r, vscode.TextEditorRevealType.InCenterIfOutsideViewport);
  }
}

// ---------- trees ----------

/** @typedef {{kind: "branch" | "group" | "dir" | "def" | "route" | "reach", uri?: string, label: string, filter?: "code" | "tests" | "routes", routes?: string[], route?: any, name?: string}} CodeNode */

/** The namespace tree, with code, tests and routes kept apart. @implements {vscode.TreeDataProvider<CodeNode>} */
class CodebaseTree {
  constructor() {
    /** @type {vscode.EventEmitter<CodeNode | undefined>} */
    this.emitter = new vscode.EventEmitter();
    this.onDidChangeTreeData = this.emitter.event;
  }
  refresh() {
    this.emitter.fire(undefined);
  }
  /** @param {CodeNode} n */
  getTreeItem(n) {
    const C = vscode.TreeItemCollapsibleState;
    const state = n.kind === "def" || n.kind === "reach" ? C.None : n.kind === "dir" || n.kind === "route" ? C.Collapsed : C.Expanded;
    const item = new vscode.TreeItem(n.label, state);
    if (n.uri && (n.kind === "def" || n.kind === "dir")) item.resourceUri = vscode.Uri.parse(n.uri);
    if (n.uri && (n.kind === "def" || n.kind === "reach" || n.kind === "route")) item.command = { command: "vscode.open", title: "Open", arguments: [vscode.Uri.parse(n.uri)] };
    if (n.kind === "def") {
      item.contextValue = n.filter === "tests" ? "test" : "def";
      if (n.filter === "tests") item.iconPath = new vscode.ThemeIcon("beaker");
      else if (n.routes?.length) {
        item.iconPath = new vscode.ThemeIcon("globe");
        item.description = n.routes.join(", ");
      }
    }
    if (n.kind === "branch") item.iconPath = new vscode.ThemeIcon("git-branch");
    if (n.kind === "group") item.iconPath = new vscode.ThemeIcon(n.filter === "tests" ? "beaker" : n.filter === "routes" ? "globe" : "symbol-namespace");
    if (n.kind === "route") {
      const r = n.route;
      item.description = `${r.name}${stagedNote(r.staged, r.stagedName)}${r.live && !r.current && !r.staged ? " · branch differs" : ""}`;
      item.tooltip = `${r.env} ${r.route} -> ${r.name} ${r.hash ?? ""}${r.staged ? `\n${stagedNote(r.staged, r.stagedName).slice(3)}` : ""}\nreaches: ${r.reaches.join(", ")}`;
      item.iconPath = new vscode.ThemeIcon(r.staged ? "clock" : r.live ? "globe" : "circle-outline");
      item.contextValue = "route";
    }
    if (n.kind === "reach") item.iconPath = new vscode.ThemeIcon("symbol-function");
    return item;
  }
  /** @param {CodeNode} [n] @returns {Promise<CodeNode[]>} */
  async getChildren(n) {
    if (!running()) return [];
    if (!n) {
      const b = branch();
      return [{ kind: "branch", uri: `shadow://${encodeURIComponent(b)}/`, label: b }];
    }
    if (n.kind === "branch") {
      const env = environment();
      return [
        { kind: "group", uri: n.uri, label: "Code", filter: "code" },
        { kind: "group", uri: n.uri, label: "Tests", filter: "tests" },
        { kind: "group", label: env ? `Routes in ${env}` : "Routes", filter: "routes" },
      ];
    }
    if (n.filter === "routes" && n.kind === "group") {
      /** @type {any[]} */
      const routes = await req("shadow/routes", { branch: branch(), env: environment() || undefined });
      return routes.map((r) => ({ kind: "route", label: environment() ? r.route : `${r.env}  ${r.route}`, uri: r.uri, route: r }));
    }
    if (n.kind === "route") {
      const r = n.route;
      return r.reaches.filter((/** @type {string} */ x) => x !== r.name).map((/** @type {string} */ x) => ({ kind: "reach", label: x, uri: defUri(branch(), x).toString() }));
    }
    const u = /** @type {string} */ (n.uri);
    const base = u.endsWith("/") ? u : u + "/";
    /** @type {{name: string, type: "file" | "dir", routes?: string[]}[]} */
    const entries = await req("shadow/list", { uri: base, filter: n.filter });
    return entries.map((e) => ({
      kind: e.type === "dir" ? "dir" : "def",
      uri: base + encodeURIComponent(e.name) + (e.type === "dir" ? "/" : ""),
      label: e.type === "dir" ? e.name : e.name.replace(/\.shd$/, ""),
      name: e.type === "dir" ? undefined : (base.replace(/^shadow:\/\/[^/]*\//, "").split("/").filter(Boolean).map(decodeURIComponent).concat(e.name.replace(/\.shd$/, ""))).join("."),
      filter: n.filter,
      routes: e.routes,
    }));
  }
}

/** @typedef {{kind: "branch", b: any} | {kind: "patch", p: any}} BranchNode */

/** Branches, with their history. @implements {vscode.TreeDataProvider<BranchNode>} */
class BranchesTree {
  constructor() {
    /** @type {vscode.EventEmitter<BranchNode | undefined>} */
    this.emitter = new vscode.EventEmitter();
    this.onDidChangeTreeData = this.emitter.event;
  }
  refresh() {
    this.emitter.fire(undefined);
  }
  /** @param {BranchNode} n */
  getTreeItem(n) {
    if (n.kind === "branch") {
      const b = n.b;
      const item = new vscode.TreeItem(b.name, vscode.TreeItemCollapsibleState.Collapsed);
      const here = b.name === branch();
      item.description = `${shortHash(b.ns)}${here ? " · current" : ""}${b.last ? ` · ${b.last.intent}` : ""}`;
      item.tooltip = b.last ? `${b.seq} patch(es); last by ${b.last.author} at ${b.last.time}: ${b.last.intent}` : "no patches yet";
      item.iconPath = new vscode.ThemeIcon(here ? "check" : "git-branch");
      item.contextValue = "branch";
      return item;
    }
    const p = n.p;
    const item = new vscode.TreeItem(p.intent);
    item.description = `${p.author} · ${p.time.slice(0, 16).replace("T", " ")}`;
    item.tooltip = `${shortHash(p.hash)}\n${p.ops.join("\n")}`;
    item.iconPath = new vscode.ThemeIcon("git-commit");
    return item;
  }
  /** @param {BranchNode} [n] @returns {Promise<BranchNode[]>} */
  async getChildren(n) {
    if (!running()) return [];
    if (!n) return (await req("shadow/branches", {})).map((/** @type {any} */ b) => ({ kind: "branch", b }));
    if (n.kind === "branch") return (await req("shadow/log", { branch: n.b.name, limit: 30 })).map((/** @type {any} */ p) => ({ kind: "patch", p }));
    return [];
  }
}

/** @typedef {{kind: "env", e: any} | {kind: "info", label: string, description?: string, icon: string, uri?: string, context?: string, route?: string, env?: string, request?: string}} EnvNode */

/** Environments: what each one serves, grants and can roll back to. @implements {vscode.TreeDataProvider<EnvNode>} */
class EnvironmentsTree {
  constructor() {
    /** @type {vscode.EventEmitter<EnvNode | undefined>} */
    this.emitter = new vscode.EventEmitter();
    this.onDidChangeTreeData = this.emitter.event;
  }
  refresh() {
    this.emitter.fire(undefined);
  }
  /** @param {EnvNode} n */
  getTreeItem(n) {
    if (n.kind === "env") {
      const e = n.e;
      const here = e.env === environment();
      const item = new vscode.TreeItem(e.env, here ? vscode.TreeItemCollapsibleState.Expanded : vscode.TreeItemCollapsibleState.Collapsed);
      item.description = `${e.ns ? `serves ${shortHash(e.ns)}` : "nothing promoted"}${e.strict ? " · strict" : ""}${here ? " · current" : ""}`;
      item.tooltip = `seq ${e.seq}, last signed by ${e.signer}`;
      item.iconPath = new vscode.ThemeIcon(here ? "check" : "server-environment");
      item.contextValue = "env";
      return item;
    }
    const item = new vscode.TreeItem(n.label);
    item.description = n.description;
    item.iconPath = new vscode.ThemeIcon(n.icon);
    if (n.uri) item.command = { command: "vscode.open", title: "Open", arguments: [vscode.Uri.parse(n.uri)] };
    if (n.request) item.command = { command: "shadowlang.reviewRequest", title: "Review", arguments: [n] };
    if (n.context) item.contextValue = n.context;
    return item;
  }
  /** @param {EnvNode} [n] @returns {Promise<EnvNode[]>} */
  async getChildren(n) {
    if (!running()) return [];
    if (!n) return (await req("shadow/envs", {})).map((/** @type {any} */ e) => ({ kind: "env", e }));
    if (n.kind !== "env") return [];
    const e = n.e;
    /** @type {EnvNode[]} */
    const out = [{ kind: "info", label: "grants", description: `{${e.grants.join(", ")}}`, icon: "key", context: "grants", env: e.env }];
    // Strict environments: changes waiting for a person to approve with their own key.
    if (e.strict) {
      for (const r of await req("shadow/requests", { env: e.env }).catch(() => [])) {
        out.push({
          kind: "info",
          label: `waiting for approval: ${r.kind}`,
          description: `${r.id} · needs ${r.needs.min}${r.approvedBy.length ? ` · approved by ${r.approvedBy.join(", ")}` : ""} · ${r.needs.reasons.join("; ")}`,
          icon: "shield",
          context: "request",
          env: e.env,
          request: r.id,
        });
      }
    }
    const st = e.staged ?? { added: [], removed: [], changed: [] };
    for (const route of [...new Set([...Object.keys(e.routes), ...Object.keys(e.entries)])].sort()) {
      const name = e.routes[route] ?? "";
      const pinned = e.entries[route];
      const staged = st.added.includes(route) ? "added" : st.removed.includes(route) ? "removed" : st.changed.includes(route) ? "changed" : undefined;
      out.push({
        kind: "info",
        label: route,
        description: `${name}${pinned ? ` ${shortHash(pinned)}` : ""}${stagedNote(staged, name)}`,
        icon: staged ? "clock" : pinned ? "globe" : "circle-outline",
        uri: pinned ? (name ? vscode.Uri.from({ scheme: "shadow", authority: "~ns", path: `/${e.ns}/${String(name).split(".").join("/")}.shd` }) : versionUri(pinned, "handler")).toString() : undefined,
        context: "envRoute",
        route,
        env: e.env,
      });
    }
    out.push({ kind: "info", label: "rollback window", description: e.history.length ? e.history.slice(-3).map(shortHash).join(", ") : "(none)", icon: "history" });
    return out;
  }
}

/** What waits for the next promote. @param {string | undefined} staged @param {string} [to] */
function stagedNote(staged, to) {
  if (staged === "added") return " · staged: live at the next promote";
  if (staged === "removed") return " · staged removal: gone at the next promote";
  if (staged === "changed") return ` · staged: points at ${to} after the next promote`;
  return "";
}

/** @param {string} h */
function shortHash(h) {
  const m = /^sh1_([0-9a-f]{10})/.exec(h ?? "");
  return m ? `#${m[1]}` : h;
}

// ---------- commands ----------

async function workbenchCommand() {
  const value = await vscode.window.showInputBox({
    prompt: "Definitions to pull in (space separated), or a query: : Text -> Int, !Net, GET /notes/1",
    placeHolder: "notes.add notes.get",
  });
  if (!value?.trim()) return;
  const looksLikeQuery = /^[:!/]|->|^(GET|POST|PUT|DELETE|PATCH)\s/i.test(value.trim());
  const params = looksLikeQuery ? { query: value.trim() } : { names: value.trim().split(/[\s,]+/) };
  await openWorkbench(await req("shadow/workbench", { ...params, branch: branch() }));
}

async function workbenchCallers() {
  const editor = vscode.window.activeTextEditor;
  const word = editor && editor.document.getText(editor.document.getWordRangeAtPosition(editor.selection.active));
  const name = await vscode.window.showInputBox({ prompt: "Open this definition and everything that uses it", value: word ?? "" });
  if (name) await openWorkbench(await req("shadow/workbench", { callersOf: name, branch: branch() }));
}

/** @param {string} uri @param {{line: number, character: number}} pos */
async function showReferences(uri, pos) {
  const target = vscode.Uri.parse(uri);
  const position = new vscode.Position(pos.line, pos.character);
  /** @type {vscode.Location[]} */
  const locations = await vscode.commands.executeCommand("vscode.executeReferenceProvider", target, position);
  await vscode.commands.executeCommand("editor.action.showReferences", target, position, locations);
}

/** @param {string} name @param {string} yours @param {string} b */
async function compare(name, yours, b) {
  await vscode.commands.executeCommand("vscode.diff", versionUri(yours, name), defUri(b, name), `${name}: the version you opened ↔ ${b} now`);
}

/** The tests that reach a definition: open one, or the definition with all of them in a workbench. @param {string} subject @param {string[]} tests @param {string} b */
async function showTests(subject, tests, b) {
  const all = { label: `$(files) Open ${subject} with its ${tests.length} test${tests.length === 1 ? "" : "s"} in a workbench`, all: true };
  const pick = await vscode.window.showQuickPick([all, ...tests.map((t) => ({ label: `$(beaker) ${t}`, name: t }))], {
    placeHolder: `Tests that reach ${subject}, directly or through other code`,
  });
  if (!pick) return;
  if ("all" in pick) await openWorkbench(await req("shadow/workbench", { names: [subject, ...tests], branch: b }));
  else await openAt(defUri(b, pick.name));
}

/** @param {string[]} names @param {string} b */
async function openNames(names, b) {
  if (names.length === 1) return openAt(defUri(b, names[0]));
  const pick = await vscode.window.showQuickPick(names, { placeHolder: "Open which definition?" });
  if (pick) await openAt(defUri(b, pick));
}

// ---------- controls: branches, environments, the codebase ----------

/** Set from activate: refresh every view after a change. */
let refreshAll = () => {};

/** Show a longer result (evidence, diffs, history) as a read-only document. @param {string} title @param {string} text */
async function showText(title, text) {
  const doc = await vscode.workspace.openTextDocument({ content: `${title}\n${"=".repeat(title.length)}\n\n${text}\n`, language: "plaintext" });
  await vscode.window.showTextDocument(doc, { preview: true });
}

/** Run a control, report its message, refresh the views. Errors (stale, conflict, policy) are shown, not thrown. @param {string} method @param {any} params */
async function act(method, params) {
  try {
    const r = await req(method, params);
    if (r?.message) vscode.window.showInformationMessage(`Shadow: ${r.message}`);
    refreshAll();
    return r;
  } catch (e) {
    vscode.window.showErrorMessage(`Shadow: ${/** @type {Error} */ (e).message}`);
    return undefined;
  }
}

/** @param {string} placeHolder @param {string} [exclude] @returns {Promise<string | undefined>} */
async function pickBranch(placeHolder, exclude) {
  /** @type {any[]} */
  const bs = await req("shadow/branches", {});
  const pick = await vscode.window.showQuickPick(
    bs.filter((b) => b.name !== exclude).map((b) => ({ label: b.name, description: `${shortHash(b.ns)}${b.name === branch() ? " · current" : ""}${b.last ? ` · ${b.last.intent}` : ""}` })),
    { placeHolder },
  );
  return pick?.label;
}

/** @param {string} placeHolder @param {boolean} [allowAll] @returns {Promise<string | undefined>} */
async function pickEnv(placeHolder, allowAll) {
  /** @type {any[]} */
  const es = await req("shadow/envs", {});
  if (!es.length && !allowAll) {
    vscode.window.showInformationMessage("No environments yet. Create one with Shadow: Create environment.");
    return undefined;
  }
  const items = es.map((e) => ({ label: e.env, description: `${e.ns ? `serves ${shortHash(e.ns)}` : "nothing promoted"}${e.env === environment() ? " · current" : ""}` }));
  if (allowAll) items.unshift({ label: "(all environments)", description: "" });
  const pick = await vscode.window.showQuickPick(items, { placeHolder });
  return pick?.label;
}

/** Tree items pass their node; the palette passes nothing. @param {any} node */
const branchOf = (node) => node?.b?.name;
/** @param {any} node */
const envOf = (node) => node?.e?.env ?? node?.env ?? node?.route?.env;

/** Go to another branch, with the files of the folder unless the setting names a branch. @param {string} b */
async function goTo(b) {
  const folder = firstFolder();
  if (cfg().get("branch", "") || !folder || !shadow) return void (await cfg().update("branch", b, vscode.ConfigurationTarget.Workspace));
  const inFolder = (/** @type {vscode.TextDocument} */ d) => d.isDirty && d.uri.scheme === "file" && d.uri.fsPath.startsWith(folder + path.sep);
  if (vscode.workspace.textDocuments.some(inFolder)) return void vscode.window.showWarningMessage("Shadow: save or revert your open files first, then switch.");
  const { command, env } = shadow;
  execFile(command, ["switch", b], { cwd: folder, env: { ...env, NO_COLOR: "1" } }, (failed, out, err) => {
    const [first, ...more] = (failed ? err || failed.message : out).trim().split("\n");
    if (failed) return void vscode.window.showErrorMessage(`Shadow: ${first}`);
    if (more.length) output.info([first, ...more].join("\n"));
    const stays = more.filter((l) => l.trim().startsWith("!")).map((l) => l.trim().slice(2));
    if (stays.length) vscode.window.showWarningMessage(`Shadow: ${stays.join(". ")}`);
    else vscode.window.showInformationMessage(`Shadow: ${first.replace(/^✓ /, "")}`);
  });
}

/** @param {any} [node] */
async function switchBranch(node) {
  const b = branchOf(node) ?? (await pickBranch(`Work on which branch? (now ${branch()})`));
  if (b && b !== branch()) await goTo(b);
}

/** @param {any} [node] */
async function fork(node) {
  const from = branchOf(node) ?? branch();
  const to = await vscode.window.showInputBox({ prompt: `Fork ${from} (constant time: a new pointer to the same code)`, placeHolder: "sandbox/my-change" });
  if (!to) return;
  if (await act("shadow/fork", { from, to })) {
    const sw = await vscode.window.showInformationMessage(`Switch to ${to}?`, "Switch");
    if (sw) await goTo(to);
  }
}

/** @param {any} [node] */
async function merge(node) {
  const from = branchOf(node) ?? (await pickBranch("Merge which branch?"));
  if (!from) return;
  const into = await pickBranch(`Merge ${from} into which branch?`, from);
  if (!into) return;
  const r = await act("shadow/merge", { from, into });
  if (r?.text && !r.result?.noop) output.info(r.text);
}

/** @param {any} [node] */
async function diff(node) {
  const a = branchOf(node) ?? branch();
  const b = await pickBranch(`Compare ${a} with which branch?`, a);
  if (!b) return;
  /** @type {any[]} */
  const rows = await req("shadow/diff", { a, b });
  if (!rows.length) return void vscode.window.showInformationMessage(`Shadow: ${a} and ${b} have the same code.`);
  /** @type {(vscode.QuickPickItem & {row: any})[]} */
  const items = rows.map((r) => ({ label: `${r.op} ${r.name}`, description: r.op === "~" ? `${shortHash(r.from)} -> ${shortHash(r.to)}` : r.op === "+" ? `only on ${b}` : `only on ${a}`, row: r }));
  const pick = await vscode.window.showQuickPick(items, { placeHolder: `${rows.length} definition(s) differ between ${a} and ${b}. Pick one to compare.` });
  if (!pick) return;
  const r = pick.row;
  if (r.op === "~") await vscode.commands.executeCommand("vscode.diff", defUri(a, r.name), defUri(b, r.name), `${r.name}: ${a} ↔ ${b}`);
  else await openAt(defUri(r.op === "+" ? b : a, r.name));
}

/** @param {any} [node] */
async function history(node) {
  const b = branchOf(node) ?? branch();
  /** @type {any[]} */
  const log = await req("shadow/log", { branch: b, limit: 100 });
  await showText(`History of ${b}`, log.map((p) => `${shortHash(p.hash)}  ${p.time}  ${p.author}\n  ${p.intent}\n${p.ops.map((/** @type {string} */ o) => `    ${o}`).join("\n")}`).join("\n\n") || "(no patches)");
}

/** @param {any} [node] */
async function switchEnvironment(node) {
  const e = envOf(node) ?? (await pickEnv(`Look at which environment? (now ${environment() || "all"})`, true));
  if (e === undefined) return;
  await cfg().update("environment", e === "(all environments)" ? "" : e, vscode.ConfigurationTarget.Workspace);
}

async function createEnvironment() {
  const env = await vscode.window.showInputBox({ prompt: "New environment name. Strict environments (human approval) are declared in the trust log: shadow env create <name> --strict", placeHolder: "staging" });
  if (!env) return;
  const grants = await vscode.window.showInputBox({ prompt: "Effects to grant (comma separated). Granting needs a human signer.", value: "Db, Log" });
  if (grants === undefined) return;
  await act("shadow/env/create", { env, grants });
}

/** @param {any} [node] */
async function editGrants(node) {
  const env = envOf(node) ?? (await pickEnv("Change grants on which environment?"));
  if (!env) return;
  /** @type {any[]} */
  const es = await req("shadow/envs", {});
  const cur = es.find((e) => e.env === env);
  const all = ["Db", "Http", "Net", "Clock", "Random", "Log", "Secrets", "Declassify"];
  const picks = await vscode.window.showQuickPick(
    all.map((g) => ({ label: g, picked: cur?.grants.includes(g), description: g === "Net" || g === "Declassify" ? "irreversible" : "" })),
    { canPickMany: true, placeHolder: `Effects ${env} may perform` },
  );
  if (picks) await act("shadow/env/set", { env, grants: picks.map((p) => p.label) });
}

/** @param {any} [node] */
async function addRoute(node) {
  const env = envOf(node) ?? (await pickEnv("Add a route to which environment?"));
  if (!env) return;
  const route = await vscode.window.showInputBox({ prompt: "Route: method and path, with :params", placeHolder: "GET /notes/:id" });
  if (!route) return;
  const name = await vscode.window.showInputBox({ prompt: `Which definition handles ${route}?`, placeHolder: "notes.show" });
  if (name) await stageRoutes(env, { routes: { [route.trim()]: name.trim() } });
}

/** Route changes are staged: nothing served changes until a promote, which runs the checks and asks for approval where the policy does. @param {string} env @param {any} change */
async function stageRoutes(env, change) {
  try {
    await req("shadow/env/set", { env, ...change });
  } catch (e) {
    return void vscode.window.showErrorMessage(`Shadow: ${/** @type {Error} */ (e).message}`);
  }
  refreshAll();
  const go = await vscode.window.showInformationMessage(`Route change staged on ${env}. It goes live at the next promote.`, "Promote now");
  if (go) await promote({ env });
}

/** @param {any} [node] */
async function removeRoute(node) {
  const env = envOf(node) ?? (await pickEnv("Remove a route from which environment?"));
  if (!env) return;
  let route = typeof node?.route === "string" ? node.route : node?.route?.route;
  if (typeof route !== "string") {
    /** @type {any[]} */
    const es = await req("shadow/envs", {});
    route = await vscode.window.showQuickPick(Object.keys(es.find((e) => e.env === env)?.routes ?? {}), { placeHolder: `Remove which route from ${env}?` });
  }
  if (route) await stageRoutes(env, { removeRoutes: [route] });
}

/** @param {any} [node] */
async function check(node) {
  const target = envOf(node) || environment() || (await pickEnv(`Check promoting ${branch()} to which environment?`));
  if (!target) return;
  try {
    const r = await req("shadow/check", { env: target, from: branch() });
    await showText(`Evidence for promoting ${branch()} to ${target}${r.blocked.length ? " (would be BLOCKED)" : ""}`, r.text);
  } catch (e) {
    vscode.window.showErrorMessage(`Shadow: ${/** @type {Error} */ (e).message}`);
  }
}

/** @param {any} [node] */
async function promote(node) {
  const env = envOf(node) || environment() || (await pickEnv(`Promote ${branch()} to which environment?`));
  if (!env) return;
  const go = await vscode.window.showWarningMessage(`Promote ${branch()} to ${env}? It moves ${env}'s pointer; rollback is one click.`, { modal: true }, "Promote");
  if (!go) return;
  const r = await act("shadow/promote", { env, from: branch() });
  if (r?.status === "pending") return waitForApproval(env, r, () => act("shadow/promote", { env, from: branch() }));
  if (r?.status !== "blocked") return;
  await showText(`Promotion of ${branch()} to ${env} was blocked`, r.text);
  vscode.window.showWarningMessage(`${env} was not promoted: ${r.blocked.join("; ")}`);
}

/**
 * A strict environment waits for a person to approve with their security key or passkey.
 * The editor never approves: it opens the approval page (or shows the command), then finishes.
 * @param {string} env @param {any} r @param {() => Promise<any>} retry
 */
async function waitForApproval(env, r, retry) {
  const actions = [...(r.link ? ["Open approval page"] : []), "Copy approve command", "Finish (after approving)"];
  for (;;) {
    const pick = await vscode.window.showInformationMessage(
      `${env} needs ${r.needs?.min ?? 1} person's approval (request ${r.request}). Approve on your own device with a passkey, Windows Hello or a security key.${r.approvedBy?.length ? ` Approved so far by ${r.approvedBy.join(", ")}.` : ""}`,
      ...actions,
    );
    if (!pick) return;
    if (pick === "Open approval page") await vscode.env.openExternal(vscode.Uri.parse(r.link));
    else if (pick === "Copy approve command") await vscode.env.clipboard.writeText(r.command);
    else {
      const done = await retry();
      if (done?.status !== "pending") return;
      r = done;
    }
  }
}

/**
 * Show what a person would approve: the review screen, rebuilt from fresh evidence.
 * Approving itself happens on the approval page or with `shadow approve`, never here.
 * @param {any} node
 */
async function reviewRequest(node) {
  if (!node?.request) return;
  const r = await req("shadow/review", { env: node.env, id: node.request }).catch((/** @type {any} */ e) => {
    vscode.window.showErrorMessage(`Shadow: ${e.message ?? e}`);
    return null;
  });
  if (!r) return;
  await showText(`Approval request ${node.request} for ${node.env}`, r.text);
  const actions = [...(r.link ? ["Open approval page"] : []), "Copy approve command"];
  const pick = await vscode.window.showInformationMessage(`Approve ${node.request} on your own device: the approval page (passkey, Windows Hello) or \`shadow approve\` with a security key.`, ...actions);
  if (pick === "Open approval page") await vscode.env.openExternal(vscode.Uri.parse(r.link));
  else if (pick === "Copy approve command") await vscode.env.clipboard.writeText(r.command);
}

/** @param {any} [node] */
async function rollback(node) {
  const env = envOf(node) || environment() || (await pickEnv("Roll back which environment?"));
  if (!env) return;
  const go = await vscode.window.showWarningMessage(`Roll ${env} back to the version it served before?`, { modal: true }, "Roll back");
  if (!go) return;
  const r = await act("shadow/rollback", { env });
  if (r?.status === "pending") await waitForApproval(env, r, () => act("shadow/rollback", { env }));
}

/** @param {vscode.ExtensionContext} context @param {any} [node] */
async function serveEnv(context, node) {
  const env = envOf(node) || environment() || (await pickEnv("Serve which environment?"));
  if (!env) return;
  const port = await vscode.window.showInputBox({ prompt: `Port to serve ${env} on`, value: "8080" });
  if (!port) return;
  const term = vscode.window.createTerminal({
    name: `shadow serve ${env}`,
    shellPath: shadowPath(context),
    shellArgs: ["serve", env, "--port", port],
    env: { SHADOW_HOME: shadowHome(), SHADOW_AS: identity() },
  });
  term.show();
  vscode.window.showInformationMessage(`Serving ${env} on http://localhost:${port}. Requests show up under Requests.`, "Open in browser").then((x) => {
    if (x) vscode.env.openExternal(vscode.Uri.parse(`http://localhost:${port}/`));
  });
}

async function runTests() {
  const r = await act("shadow/test", { branch: branch() });
  if (!r) return;
  const lines = r.results.map((/** @type {any} */ t) => `${t.pass ? "✓" : "✗"} ${t.name}${t.cached ? "  (cached by hash)" : ""}${t.error ? `: ${t.error.replaceAll("\n", "\n    ")}` : ""}`);
  output.info(`tests on ${branch()}:\n${lines.join("\n")}`);
  if (r.results.some((/** @type {any} */ t) => !t.pass)) output.show(true);
}

/** The definition a command is about: a tree item, else the definition under the cursor. @param {any} [node] */
async function subjectName(node) {
  if (node?.name) return node.name;
  if (node?.route?.name) return node.route.name;
  const ed = vscode.window.activeTextEditor;
  if (ed?.document.languageId === "shadowlang") {
    /** @type {any[] | undefined} */
    const syms = await vscode.commands.executeCommand("vscode.executeDocumentSymbolProvider", ed.document.uri);
    const at = syms?.find((s) => (s.range ?? s.location?.range).contains(ed.selection.active));
    if (at) return at.name;
  }
  return vscode.window.showInputBox({ prompt: "Which definition?" });
}

/** @param {any} [node] */
async function runDefinition(node) {
  const name = await subjectName(node);
  if (!name) return;
  const raw = await vscode.window.showInputBox({ prompt: `Arguments for ${name}, separated by | (Text as typed, everything else as JSON)`, placeHolder: "Ada | 42" });
  if (raw === undefined) return;
  try {
    const r = await req("shadow/run", { name, args: raw.trim() ? raw.split("|").map((x) => x.trim()) : [], branch: branch() });
    vscode.window.showInformationMessage(`${name} → ${r.value}${r.effects.length ? `   (effects, with test handlers: ${r.effects.join(", ")})` : ""}`);
  } catch (e) {
    vscode.window.showErrorMessage(`Shadow: ${/** @type {Error} */ (e).message}`);
  }
}

/** @param {any} [node] */
async function renameDef(node) {
  const from = await subjectName(node);
  if (!from) return;
  const to = await vscode.window.showInputBox({ prompt: `Rename ${from} to (no hash changes, nothing redeploys)`, value: from });
  if (to && to !== from) await act("shadow/rename", { from, to, branch: branch() });
}

/** @param {any} [node] */
async function deleteDef(node) {
  const name = await subjectName(node);
  if (!name) return;
  const go = await vscode.window.showWarningMessage(`Delete ${name} from ${branch()}? It is refused if anything still uses it.`, { modal: true }, "Delete");
  if (go) await act("shadow/delete", { name, branch: branch() });
}

/** @param {vscode.ExtensionContext} context */
function registerControls(context) {
  const reg = (/** @type {string} */ id, /** @type {(...args: any[]) => any} */ fn) => vscode.commands.registerCommand(id, fn);
  context.subscriptions.push(
    reg("shadowlang.switchBranch", switchBranch),
    reg("shadowlang.fork", fork),
    reg("shadowlang.merge", merge),
    reg("shadowlang.diff", diff),
    reg("shadowlang.history", history),
    reg("shadowlang.switchEnvironment", switchEnvironment),
    reg("shadowlang.createEnvironment", createEnvironment),
    reg("shadowlang.editGrants", editGrants),
    reg("shadowlang.addRoute", addRoute),
    reg("shadowlang.removeRoute", removeRoute),
    reg("shadowlang.check", check),
    reg("shadowlang.promote", promote),
    reg("shadowlang.rollback", rollback),
    reg("shadowlang.reviewRequest", reviewRequest),
    reg("shadowlang.serve", (node) => serveEnv(context, node)),
    reg("shadowlang.runTests", runTests),
    reg("shadowlang.runDefinition", runDefinition),
    reg("shadowlang.rename", renameDef),
    reg("shadowlang.delete", deleteDef),
  );
}

// ---------- activation ----------

/** @param {string} message */
async function startupError(message) {
  output.error(message);
  const pick = await vscode.window.showErrorMessage(`Shadowlang: ${message}`, "Show output", "Open settings");
  if (pick === "Show output") output.show();
  if (pick === "Open settings") vscode.commands.executeCommand("workbench.action.openSettings", "shadowlang");
}

/** Whether the shadow binary runs. Returns an error message, or null when it is fine. @param {string} shadow */
function checkShadow(shadow) {
  const r = spawnSync(shadow, ["version"], { encoding: "utf8" });
  if (r.error || r.status !== 0) {
    return `cannot run '${shadow}' (${r.error?.message ?? r.stderr?.trim() ?? "exit " + r.status}). Install shadow (cargo install --path rust/crates/shadow-cli in the shadowlang repo), or set shadowlang.path to the shadow binary.`;
  }
  return null;
}

/** @param {vscode.ExtensionContext} context */
async function start(context) {
  client = undefined;
  const command = shadowPath(context);
  const bad = checkShadow(command);
  if (bad) return startupError(bad);
  const env = { ...process.env, SHADOW_HOME: shadowHome(), SHADOW_AS: identity() };
  shadow = { command, env };
  const run = { command, args: ["lsp"], options: { env }, transport: TransportKind.stdio };
  output.info(`starting: ${run.command} ${run.args.join(" ")}  (SHADOW_HOME=${env.SHADOW_HOME}, saving as ${env.SHADOW_AS})`);
  const c = new LanguageClient(
    "shadowlang",
    "Shadowlang",
    { run, debug: run },
    {
      documentSelector: [{ scheme: "file", language: "shadowlang" }, { scheme: "shadow" }, { scheme: "untitled", language: "shadowlang" }],
      initializationOptions: { branch: cfg().get("branch", "") || undefined },
      outputChannel: output,
    },
  );
  try {
    await c.start();
    client = c;
    output.info("language server running");
  } catch (e) {
    await startupError(`the language server did not start: ${/** @type {Error} */ (e).message}`);
  }
}

/** @param {vscode.ExtensionContext} context */
async function activate(context) {
  output = vscode.window.createOutputChannel("Shadowlang", { log: true });
  const shadowFs = new ShadowFs();
  const codebase = new CodebaseTree();
  const branches = new BranchesTree();
  const environments = new EnvironmentsTree();
  refreshAll = () => {
    codebase.refresh();
    branches.refresh();
    environments.refresh();
  };
  const branchItem = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 50);
  const envItem = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 49);
  const showStatus = () => {
    branchItem.text = `$(git-branch) ${branch()}`;
    branchItem.tooltip = "Shadowlang branch you work on. Click to switch.";
    branchItem.command = "shadowlang.switchBranch";
    branchItem.show();
    envItem.text = `$(server-environment) ${environment() || "all envs"}`;
    envItem.tooltip = "Shadowlang environment you are looking at (routes, promote, rollback). Click to switch.";
    envItem.command = "shadowlang.switchEnvironment";
    envItem.show();
  };
  showStatus();
  registerControls(context);
  // `shadow switch` in a terminal.
  const switched = vscode.workspace.createFileSystemWatcher(new vscode.RelativePattern(vscode.Uri.file(shadowHome()), "config.json"));
  const follow = () => {
    showStatus();
    refreshAll();
  };
  switched.onDidChange(follow);
  switched.onDidCreate(follow);
  context.subscriptions.push(
    output,
    switched,
    branchItem,
    envItem,
    vscode.workspace.registerFileSystemProvider("shadow", shadowFs, { isCaseSensitive: true }),
    vscode.window.registerTreeDataProvider("shadowlang.codebase", codebase),
    vscode.window.registerTreeDataProvider("shadowlang.branches", branches),
    vscode.window.registerTreeDataProvider("shadowlang.environments", environments),
    vscode.workspace.onWillSaveTextDocument(onWillSave),
    vscode.workspace.onDidSaveTextDocument(() => refreshAll()),
    vscode.commands.registerCommand("shadowlang.find", findCode),
    vscode.commands.registerCommand("shadowlang.workbench", workbenchCommand),
    vscode.commands.registerCommand("shadowlang.workbenchCallers", workbenchCallers),
    vscode.commands.registerCommand("shadowlang.showReferences", showReferences),
    vscode.commands.registerCommand("shadowlang.compare", compare),
    vscode.commands.registerCommand("shadowlang.showTests", showTests),
    vscode.commands.registerCommand("shadowlang.openNames", openNames),
    vscode.commands.registerCommand("shadowlang.noop", () => {}),
    vscode.commands.registerCommand("shadowlang.refresh", () => refreshAll()),
    vscode.commands.registerCommand("shadowlang.restart", async () => {
      if (running()) await client?.stop();
      await start(context);
      refreshAll();
    }),
    vscode.workspace.onDidChangeConfiguration(async (e) => {
      if (!e.affectsConfiguration("shadowlang")) return;
      showStatus();
      // Branch and environment are passed with each request; only server settings need a restart.
      const serverSettings = ["home", "path", "identity", "branch"].some((k) => e.affectsConfiguration(`shadowlang.${k}`));
      if (serverSettings) {
        if (running()) await client?.stop();
        await start(context);
      }
      refreshAll();
    }),
  );
  await start(context);
  refreshAll();
}

async function deactivate() {
  if (running()) await client?.stop();
}

module.exports = { activate, deactivate };

import { lstat, realpath } from "node:fs/promises";
import { homedir } from "node:os";
import { extname, isAbsolute, join, relative, resolve, sep } from "node:path";

const documentTypes: Record<string, true> = {
  ".md": true, ".markdown": true, ".txt": true, ".pdf": true, ".doc": true, ".docx": true, ".xlsx": true, ".xls": true, ".ppt": true, ".pptx": true, ".csv": true, ".tsv": true,
  ".json": true, ".xml": true, ".yaml": true, ".yml": true, ".rtf": true, ".odt": true, ".ods": true, ".odp": true, ".html": true, ".htm": true, ".epub": true, ".drawio": true, ".ipynb": true,
  ".png": true, ".jpg": true, ".jpeg": true, ".gif": true, ".webp": true, ".svg": true, ".heic": true, ".mp3": true, ".wav": true, ".m4a": true, ".mp4": true, ".mov": true,
};
const outside = (path: string) => path === ".." || path.startsWith(`..${sep}`) || isAbsolute(path);

/** Authorize a workspace document or directory before dispatching to the system handler. */
export async function openResultFile(input: unknown, workspace: string | null, openPath: (path: string, directory: boolean) => Promise<string>): Promise<void> {
  if (!input || typeof input !== "object" || Array.isArray(input) || Object.keys(input).length !== 1 || !("path" in input) || typeof input.path !== "string" || !input.path || input.path.length > 8192 || /[\u0000-\u001f\u007f]/.test(input.path)) throw new Error("文件链接无效");
  if (!workspace || !isAbsolute(workspace)) throw new Error("当前本机工作目录不可用");
  const requested = input.path;
  if (/^[a-z][a-z\d+.-]*:/i.test(requested) && !/^[a-z]:[\\/]/i.test(requested) || requested.startsWith("//") || requested.startsWith("\\\\")) throw new Error("文件链接必须指向本机文档");
  const path = resolve(workspace, requested.startsWith("~/") ? join(homedir(), requested.slice(2)) : requested);
  const relativePath = relative(resolve(workspace), path);
  if (!relativePath || outside(relativePath)) throw new Error("只能打开当前本机工作目录内的文件");
  const parts = relativePath.split(sep);
  if (parts.some(part => part.startsWith("."))) throw new Error("不支持直接打开隐藏的文件或目录");
  let root: string;
  try { root = await realpath(workspace); } catch { throw new Error("当前本机工作目录不可用"); }
  let current = root;
  let directory = false;
  for (let index = 0; index < parts.length; index++) {
    current = join(current, parts[index]!);
    const info = await lstat(current).catch(() => { throw new Error("文件不存在或不可访问，可能已被移动"); });
    if (info.isSymbolicLink()) throw new Error("不能通过符号链接打开文件");
    directory = info.isDirectory();
    if (directory) continue;
    if (index !== parts.length - 1 || !info.isFile() || (info.mode & 0o111) !== 0 || !Object.hasOwn(documentTypes, extname(path).toLowerCase())) throw new Error("不支持直接打开此类文件");
  }
  const canonical = await realpath(current).catch(() => { throw new Error("文件不存在或不可访问，可能已被移动"); });
  if (outside(relative(root, canonical))) throw new Error("文件路径已变更，请重新确认");
  try {
    if (await openPath(canonical, directory)) throw new Error("Open failed");
  } catch { throw new Error(directory ? "系统未能打开此文件夹" : "系统未能打开此文件，请确认已安装对应软件"); }
}

import type { MouseEvent } from "react";
import type { OpenLocalFile } from "./local-files.js";
import { showToast } from "../ui/toast.js";

export function openLocalFileLink(event: MouseEvent<HTMLElement>, openFile?: OpenLocalFile) {
  const target = event.target as Element;
  const link = target.closest<HTMLAnchorElement>("a[data-local-file]");
  if (!link || !openFile) return;
  event.preventDefault();
  const path = link.dataset.localFile;
  if (!path) return;
  void openFile(path).catch(cause => showToast(cause instanceof Error ? cause.message : "文件未能打开，请确认文件仍然存在。", "error"));
}

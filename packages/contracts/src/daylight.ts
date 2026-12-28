import type {
  DaylightImportResult,
  DaylightProject,
  DaylightSnapshot,
  DaylightStatus,
  DaylightTask,
  DaylightTaskPatch,
  LegacyTodo,
} from "./generated/daylight-data.js";

export type {
  DaylightStatus,
  DaylightColor,
  DaylightPriority,
  DaylightProject,
  DaylightChecklistItem,
  DaylightTask,
  DaylightSnapshot,
  DaylightTaskPatch,
} from "./generated/daylight-data.js";

/** Async port; replay callbacks use the supplied transaction-bound port. */
export interface DaylightPort {
  snapshot(): Promise<DaylightSnapshot>;
  getTask(id: string): Promise<DaylightTask>;
  saveTask(task: DaylightTask): Promise<void>;
  saveProject(project: DaylightProject): Promise<void>;
  moveTask(id: string, status: DaylightStatus, position?: number): Promise<void>;
  deleteTask(id: string): Promise<void>;
  deleteProject(id: string): Promise<void>;
  patchTask(id: string, patch: DaylightTaskPatch): Promise<DaylightTask>;
  ensureDefaultProject(): Promise<DaylightProject>;
  importLegacy(conversationId: number, todos: readonly LegacyTodo[]): Promise<DaylightImportResult>;
  replayAction<T>(key: string, action: (port: DaylightPort) => Promise<T>): Promise<T>;
}

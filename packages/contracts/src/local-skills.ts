import type {
  LocalSkillDetail,
  LocalSkillImport,
  LocalSkillsSnapshot,
} from "./generated/local-skills-data.js";

export type * from "./generated/local-skills-data.js";

export type LocalSkillsBridge = {
  version: 1;
  list(): Promise<LocalSkillsSnapshot>;
  read(id: string): Promise<LocalSkillDetail>;
  reveal(id: string): Promise<void>;
  addDirectory(): Promise<LocalSkillsSnapshot | null>;
  removeDirectory(id: string): Promise<LocalSkillsSnapshot>;
  importSkill(): Promise<LocalSkillImport | null>;
};

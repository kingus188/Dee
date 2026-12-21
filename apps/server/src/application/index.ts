import { createPrivateConversationAccess, PrivateConversationAccessError } from "../conversation-access.js";
import { BACKGROUND_CONTEXT as ctx } from "@earendil-works/chord/context";
import { createModelCatalog, createPeerService, openRuntime, Index, type Runtime } from "@assistant/runtime";
import { independentTaskAdmitted, GOAL_READ_TOOLS, createConversationTools, createAssistant, createDailyReportTools, Delegate, createTaskCenter, createNotifier, createPersonal, createMaterials, createInvestigator, parseRepos, createEpisodes, createTeamsInbox, createTeamsReply, createTeamsAway, createMailInbox } from "@assistant/features";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { WechatChannel } from "@assistant/channel-wechat";
import type { AppConfig } from "../config.js";
import type { AppContext } from "./context.js";
import { openModelSettings } from "../model-settings.js";
import { openWechatSettings } from "../wechat-settings.js";
import { createMailService } from "../mail-service.js";
import { openTeamsStore } from "../teams-store.js";
import { createTeamsReadPort } from "../teams-read-port.js";
import { openEpisodeStore } from "../episode-store.js";
import { createSummarizer } from "../episode-model.js";
import { createSelfChatGenerator } from "../teams-self-chat.js";
import { repairConversationTitles } from "../conversation-titles.js";
import { reviewTeamsNotification } from "../teams-notifications.js";
import { createTeamsReplyPort, type TeamsSender } from "../teams-reply-port.js";
import { openDaylightStore, type DaylightStore } from "../daylight-store.js";
import { createDaylight, migrateLegacyTodos } from "@assistant/features";
import { openNotificationOutbox } from "../notification-outbox.js";
import { openBusinessDatabase } from "../postgres.js";
import { createNotesStore } from "../notes-store.js";
import { createEpisodeOpenItems } from "../episode-open-items.js";
import { createEpisodeReader } from "../episode-reader.js";
import { createConversationReader } from "../conversation-reader.js";
import { migratePersonalNotes } from "./notes-migration.js";
import { createDailyReports } from "../daily-reports.js";
import { existsSync } from "node:fs";
import { applyExecutionResult } from "./daylight-execution.js";
import type { Pool } from "pg";
import { peerDevices, schedulePeer } from "../peer-api.js";
import { DesktopTranscript, desktopPeerSessions } from "../desktop-conversations.js";

export async function createApplication(config: AppConfig): Promise<AppContext> {
  if (config.production && !config.password && !config.authDisabled) throw new Error("生产环境必须设置 DEMO_PASSWORD，或显式设置 AUTH_DISABLED=1 启用自用免登录模式");
  const modelSettings = await openModelSettings(config.dataDir, config.model, config.modelCatalogFile);
  let wechatSettings: ReturnType<typeof openWechatSettings> | undefined;
  let teamsStore: ReturnType<typeof openTeamsStore> | undefined;
  let mail: ReturnType<typeof createMailService> | undefined;
  let episodeStore: ReturnType<typeof openEpisodeStore> | undefined;
  let daylight: DaylightStore | undefined;
  let businessDatabase: Pool | undefined;
  let notifications: ReturnType<typeof openNotificationOutbox> | undefined;
  try {
    wechatSettings = openWechatSettings(config.dataDir, config.wechat);
    teamsStore = openTeamsStore(config.dataDir);
    episodeStore = openEpisodeStore(config.dataDir);
    businessDatabase = await openBusinessDatabase(config.databaseUrl, config.dataDir, config.test);
    daylight = await openDaylightStore(businessDatabase);
    const dailyReports = await createDailyReports(businessDatabase);
    const personalNotes = await createNotesStore(businessDatabase);
    const taskSource = join(config.dataDir, "daylight.sqlite"), reportSource = join(config.dataDir, "agent.sqlite");
    if (existsSync(taskSource)) await daylight.importSource(taskSource);
    if (existsSync(reportSource)) await dailyReports.importSource(reportSource);
    mail = createMailService(config.dataDir, config.offline, fetch, config.mailAccountFile);
    config = { ...config, model: modelSettings.model, wechat: wechatSettings.active };
    if (config.offline) config = { ...config, wechat: { ...config.wechat, enabled: false }, notifications: { ...config.notifications, mode: "off" } };
    if (config.wechat.enabled && (!config.wechat.webhookKey || !config.wechat.sendToken)) throw new Error("微信启用时必须设置 WECHAT_WEBHOOK_KEY 和 WECHAT_SEND_TOKEN");
    // 默认放在数据目录下；数据目录可能在读配置之后才被宿主改写，所以这里再推导。
    const materialsRoot = config.materialsRoot || join(config.dataDir, "materials");
    const teamsSender: TeamsSender = {};
    const redact = (value: unknown) => { const message = modelSettings.redact(value); return config.peerToken ? message.split(config.peerToken).join("[redacted]") : message; };
    const exitIfFatal = (error: unknown) => {
      if (error instanceof Error && /poisoned|SessionFailed|session_failed/i.test(error.name + " " + error.message)) {
        console.error("存储不可用，进程退出等待重启：", redact(error.message));
        process.exit(1);
      }
    };
    await mkdir(materialsRoot, { recursive: true });
    notifications = openNotificationOutbox(config.dataDir, config.notifications);
    const notify = createNotifier(config.notifications, notifications.enqueue);
    const tasks = createTaskCenter(notify, run => applyExecutionResult(daylight!, run));
    const { models, agentModel, label: modelLabel, configured: modelConfigured } = await createModelCatalog(
      config.model,
      config.model.api === "faux" ? (await import("./faux.js")).fauxScript : undefined,
      config.model.api === "codex" ? (await import("../codex.js")).codexApi : undefined,
    );
    if (config.wechat.enabled && !modelConfigured) throw new Error("启用微信通道前请在服务器配置模型，然后重启后端");
    let peerRuntime: Runtime | undefined;
    let episodeReader: ReturnType<typeof createEpisodeReader> | undefined;
    const readEpisodes = () => { if (!episodeReader) throw new Error("记忆查询尚未就绪"); return episodeReader; };
    let conversationReader: ReturnType<typeof createConversationReader> | undefined;
    const readConversations = () => { if (!conversationReader) throw new Error("对话查询尚未就绪"); return conversationReader; };
    const peers = createPeerService({ nodeId: "server", sourceAdmission: async (tx, conversationId) => {
      if (!peerRuntime || !episodeStore) return false;
      try { await createPrivateConversationAccess(peerRuntime, ctx, episodeStore)(conversationId, tx); return true; } catch (error) { if (error instanceof PrivateConversationAccessError) return false; throw error; }
    }, independentTask: independentTaskAdmitted, readPolicy: { revision: "server-read-v1", tools: [...GOAL_READ_TOOLS] }, configured: () => modelConfigured,
      devices: async () => (config.password || config.peerToken) && peerRuntime ? (await peerDevices(peerRuntime, ctx)).filter(item => item.online).map(item => item.deviceId) : [],
      remoteSessions: async (node, session) => {
        if (!peerRuntime || !(config.password || config.peerToken)) throw new Error("协作需要设备配对");
        return desktopPeerSessions({ ...peerRuntime, ctx }, node, session);
      },
      canAddressSession: async session => Boolean(peerRuntime) && !(await peerRuntime!.harness.snapshot(DesktopTranscript, Number(session.sessionId.slice(3)) as import("@earendil-works/pi-durable").ConversationId, ctx))?.value,
      report: error => { exitIfFatal(error); console.error("协作任务等待恢复：", redact(error instanceof Error ? error.message : error)); },
    });
    const runtime = await openRuntime({ beforeToolExecute: peers.guardTool, dataDir: config.dataDir, models, agentModel, resume: modelConfigured,
      // Old versions removed Index entries without a tombstone. Reconcile before
      // durable work resumes, retaining the runtime's existing model rebinding.
      beforeResume: async runtime => {
        peers.bind(runtime, ctx); peerRuntime = runtime;
        conversationReader = createConversationReader(runtime, ctx, episodeStore!);
        episodeReader = createEpisodeReader(runtime, ctx, episodeStore!, { offline: () => config.offline, teams: teamsSender,
          enrichOpenItems: createEpisodeOpenItems({ harness: runtime.harness, ctx, daylight: daylight!, sourceAllowed: row => episodeStore!.sourceAllowed(row.source, row.sourceRevision, row.messageIds) }).items });
        await repairConversationTitles(runtime, ctx);
        await migratePersonalNotes(runtime, personalNotes, ctx);
        // Recovery is an explicit startup write, never a side effect of GET/views.
        for (const owner of (await runtime.harness.snapshot(Index, ctx))?.items ?? []) {
          if (owner.archivedAt || owner.archivingAt) continue;
          const conversation = await runtime.harness.conversation(owner.id, ctx);
          if (conversation) await conversation.commit(async tx => { await tasks.recoverResults(tx, owner.id); }, ctx);
        }
        episodeStore!.reconcileConversations((await runtime.harness.snapshot(Index, ctx))?.items.map(item => item.id) ?? []);
      },
      extensions: [createConversationTools({ search: (caller, query) => readConversations().search(caller, query), list: (caller, query) => readConversations().list(caller, query), read: (caller, query) => readConversations().read(caller, query) }), peers.extension, createDailyReportTools(dailyReports), createDaylight(daylight), createMailInbox(mail), createAssistant(notify, daylight), Delegate, tasks.extension, createPersonal(config.knowledge), createMaterials(materialsRoot), createInvestigator({ repos: parseRepos(config.investigate.repos), dir: join(config.dataDir, "investigations"), agent: config.investigate.agent, codexBin: config.investigate.codexBin, claudeBin: config.investigate.claudeBin, notify }), createEpisodes({ search: (caller, tokens, limit, time) => readEpisodes().search(caller, tokens, limit, time), read: (caller, id, call, time) => readEpisodes().read(caller, id, call, time), openItems: (caller, days, limit) => readEpisodes().openItems(caller, days, limit) }), createTeamsInbox({ list: query => teamsStore!.list(query), records: rows => teamsStore!.records(rows),
        refresh: () => teamsSender.refresh?.() ?? Promise.resolve({ ok: false, lastSuccessAt: teamsSender.syncStatus?.().lastSuccessAt ?? null }),
        syncStatus: () => teamsSender.syncStatus?.() ?? { lastSuccessAt: null },
        read: createTeamsReadPort(teamsStore, teamsSender, config.offline) }), createTeamsReply(createTeamsReplyPort(teamsStore, teamsSender, config.offline)),
        createTeamsAway({ get: () => teamsStore!.away(), set: input => teamsStore!.setAway(input), clear: expected => teamsStore!.clearAway(expected) }), peers.accessExtension],
      onReport: error => console.error("Harness 报告：", redact(error instanceof Error ? error.message : error)),
    }, ctx);
    const wechat = config.wechat.enabled ? new WechatChannel({ ...runtime, indexDoc: Index, context: ctx, ...config.wechat, reviewNotification: source => reviewTeamsNotification(teamsStore!, teamsSender, source) }) : null;
    try {
      await migrateLegacyTodos(runtime.harness, daylight, ctx);
      if (wechat) { await wechat.linkLegacyTeams(teamsStore.notificationIds()); await wechat.start(); }
      for (const job of await peers.list()) {
        if ((modelConfigured && job.target === "server" && (job.status === "queued" || job.status === "running")) || (job.source === "server" && job.sourceSession && (job.status === "done" || job.status === "failed"))) schedulePeer(peers, job.id, error => {
          exitIfFatal(error);
          console.error("双端任务等待恢复：", redact(error instanceof Error ? error.message : error));
        });
      }
      const taskGraph = await runtime.harness.taskGraph(ctx);
      return { ...runtime, peers, config, ctx, taskGraph, tasks, notifications, daylight, dailyReports, personalNotes, businessDatabase, wechat, modelSettings, wechatSettings, teamsStore, teamsSender, mail, episodeStore, generateSelfChat: modelConfigured ? createSelfChatGenerator(models, agentModel) : undefined, summarize: createSummarizer(models, agentModel), modelLabel, modelConfigured, startedAt: new Date().toISOString(), redact, exitIfFatal };
    } catch (error) {
      wechat?.stop();
      await runtime.harness.close(ctx);
      throw error;
    }
  } catch (error) {
    await notifications?.close();
    await mail?.close();
    wechatSettings?.close();
    teamsStore?.close();
    episodeStore?.close();
    await businessDatabase?.end();
    modelSettings.close();
    throw error;
  }
}

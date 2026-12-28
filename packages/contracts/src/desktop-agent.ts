import type {
  AgentApprovalAnswer,
  AgentPermissionParameter,
  DesktopAgentModel,
  DesktopAgentSelection,
  DesktopAgentSnapshot,
  DesktopArtifact,
  DesktopConversation,
  DesktopFileRequest,
  DesktopPeerJob,
  DesktopPeerRequest,
  DesktopPeerSession,
  DesktopPeerSessionRequest,
  DesktopRunReviewInput,
  DesktopSendRequest,
  DesktopSessionRequest,
  DesktopSummaryDraft,
  DesktopSyncRequest,
} from "./generated/desktop-agent-data.js";

export type {
  DesktopAgentKind,
  AgentCapabilities,
  DesktopHandoff,
  DesktopRunReview,
  DesktopRunReviewInput,
  DesktopAgentRun,
  DesktopConversation,
  DesktopConversationUpload,
  ExternalAgentConfig,
  AgentPermissionParameter,
  DesktopPiEffort,
  DesktopAgentSelection,
  AgentQuestion,
  AgentApproval,
  AgentApprovalAnswer,
  AgentActivity,
  AgentProgress,
  ExternalAgentState,
  DesktopPeerJob,
  ConversationSyncMode,
  ConversationSyncState,
  DesktopAgentSnapshot,
} from "./generated/desktop-agent-data.js";

export type DesktopAgentBridge = {
  platform?: string;
  reviewRun?(input: DesktopRunReviewInput): Promise<void>;
  snapshot(): Promise<DesktopAgentSnapshot>;
  agentModels?(): Promise<DesktopAgentModel[]>;
  agentPermissions?(): Promise<AgentPermissionParameter[]>;
  selectAgent(input: DesktopAgentSelection): Promise<void>;
  newSession(): Promise<void>;
  generateSummaryDraft?(input: DesktopSessionRequest): Promise<DesktopSummaryDraft>;
  cancelSummaryDraft?(input: DesktopSessionRequest): Promise<void>;
  setConversationSync?(input: DesktopSyncRequest): Promise<void>;
  cancelPeer?(id: string): Promise<void>;
  answerApproval(input: AgentApprovalAnswer): Promise<void>;
  send(input: DesktopSendRequest): Promise<void>;
  openFile?(input: DesktopFileRequest): Promise<void>;
  peerSessions?(node?: string): Promise<DesktopPeerSession[]>;
  readPeerSession?(input: DesktopPeerSessionRequest): Promise<DesktopConversation>;
  sendPeer?(input: DesktopPeerRequest): Promise<DesktopPeerJob>;
  peerStatus?(id: string): Promise<DesktopPeerJob>;
  shareArtifact?(id: string): Promise<void>;
  saveArtifact?(id: string, file: string): Promise<void>;
  listArtifacts?(id: string): Promise<DesktopArtifact[]>;
  chooseWorkspace(): Promise<void>;
  chooseKnowledgeDirectory?(): Promise<void>;
  clearKnowledgeDirectory?(): Promise<void>;
  approve(id: string): Promise<void>;
  reject(id: string): Promise<void>;
  abort(): Promise<void>;
  openServer(hash?: string): Promise<void>;
  openConnection(): Promise<void>;
};

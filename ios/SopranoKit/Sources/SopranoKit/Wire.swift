// The JSON Soprano's mobile server speaks (crates/soprano-mobile/src/protocol.rs).
//
// The phone and the desktop update separately, so every field decodes leniently: a missing,
// null or retyped field takes a default and an unknown activity kind is kept as `.unknown`
// (and not drawn), instead of failing the whole inbox or conversation.

import Foundation

extension KeyedDecodingContainer {
    /// The value at `key`, or `fallback` when it is missing, null or of another type.
    func lenient<T: Decodable>(_ key: Key, _ fallback: @autoclosure () -> T) -> T {
        ((try? decodeIfPresent(T.self, forKey: key)) ?? nil) ?? fallback()
    }

    /// The value at `key`, or nil when it is missing, null or of another type.
    func optional<T: Decodable>(_ key: Key) -> T? {
        (try? decodeIfPresent(T.self, forKey: key)) ?? nil
    }
}

/// The desktop's active theme as CSS colors (`#rrggbb` or `rgba(…)`); empty strings before the
/// app published one.
public struct DesktopTheme: Codable, Sendable, Hashable {
    public var dark: Bool
    public var background: String
    public var canvas: String
    public var popover: String
    public var raised: String
    public var hover: String
    public var border: String
    public var foreground: String
    public var muted: String
    public var dim: String
    public var accent: String
    public var solid: String
    public var solidForeground: String
    public var working: String
    public var approval: String
    public var input: String
    public var failed: String
    public var done: String
    public var diffAdd: String
    public var diffDelete: String
    public var diffAddWord: String
    public var diffDeleteWord: String
    public var diffAddForeground: String
    public var diffDeleteForeground: String

    enum CodingKeys: String, CodingKey {
        case dark, background, canvas, popover, raised, hover, border, foreground, muted, dim, accent
        case solid, working, approval, input, failed, done
        case solidForeground = "solid_foreground"
        case diffAdd = "diff_add"
        case diffDelete = "diff_delete"
        case diffAddWord = "diff_add_word"
        case diffDeleteWord = "diff_delete_word"
        case diffAddForeground = "diff_add_foreground"
        case diffDeleteForeground = "diff_delete_foreground"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        dark = c.lenient(.dark, true)
        background = c.lenient(.background, "")
        canvas = c.lenient(.canvas, "")
        popover = c.lenient(.popover, "")
        raised = c.lenient(.raised, "")
        hover = c.lenient(.hover, "")
        border = c.lenient(.border, "")
        foreground = c.lenient(.foreground, "")
        muted = c.lenient(.muted, "")
        dim = c.lenient(.dim, "")
        accent = c.lenient(.accent, "")
        solid = c.lenient(.solid, "")
        solidForeground = c.lenient(.solidForeground, "")
        working = c.lenient(.working, "")
        approval = c.lenient(.approval, "")
        input = c.lenient(.input, "")
        failed = c.lenient(.failed, "")
        done = c.lenient(.done, "")
        diffAdd = c.lenient(.diffAdd, "")
        diffDelete = c.lenient(.diffDelete, "")
        diffAddWord = c.lenient(.diffAddWord, "")
        diffDeleteWord = c.lenient(.diffDeleteWord, "")
        diffAddForeground = c.lenient(.diffAddForeground, "")
        diffDeleteForeground = c.lenient(.diffDeleteForeground, "")
    }

    /// The PWA's stand-in colors (app.css), used until Soprano sent its theme.
    public static let standIn = DesktopTheme(
        dark: true, background: "#17171a", canvas: "#131316", popover: "#252528", raised: "#2c2c2e",
        hover: "rgba(255, 255, 255, 0.055)", border: "rgba(255, 255, 255, 0.094)",
        foreground: "#eeeeef", muted: "#98989b", dim: "#69696b", accent: "#7aa2f7", solid: "#eeeeef",
        solidForeground: "#111113", working: "#7aa2f7", approval: "#e0af68", input: "#bb9af7",
        failed: "#f7768e", done: "#9ece6a", diffAdd: "rgba(158, 206, 106, 0.14)",
        diffDelete: "rgba(247, 118, 142, 0.14)", diffAddWord: "rgba(158, 206, 106, 0.3)",
        diffDeleteWord: "rgba(247, 118, 142, 0.3)", diffAddForeground: "#9ece6a",
        diffDeleteForeground: "#f7768e")

    public init(
        dark: Bool, background: String, canvas: String, popover: String, raised: String, hover: String,
        border: String, foreground: String, muted: String, dim: String, accent: String, solid: String,
        solidForeground: String, working: String, approval: String, input: String, failed: String,
        done: String, diffAdd: String, diffDelete: String, diffAddWord: String, diffDeleteWord: String,
        diffAddForeground: String, diffDeleteForeground: String
    ) {
        self.dark = dark
        self.background = background
        self.canvas = canvas
        self.popover = popover
        self.raised = raised
        self.hover = hover
        self.border = border
        self.foreground = foreground
        self.muted = muted
        self.dim = dim
        self.accent = accent
        self.solid = solid
        self.solidForeground = solidForeground
        self.working = working
        self.approval = approval
        self.input = input
        self.failed = failed
        self.done = done
        self.diffAdd = diffAdd
        self.diffDelete = diffDelete
        self.diffAddWord = diffAddWord
        self.diffDeleteWord = diffDeleteWord
        self.diffAddForeground = diffAddForeground
        self.diffDeleteForeground = diffDeleteForeground
    }
}

/// The inbox: `GET /api/snapshot` and the socket's `snapshot` event.
public struct Snapshot: Decodable, Sendable, Hashable {
    public var hostName: String
    public var theme: DesktopTheme?
    public var threads: [ThreadSummary]
    public var projects: [Project]
    public var agents: [AgentProfile]
    public var accounts: [AccountGroup]
    public var automations: [AutomationItem]

    enum CodingKeys: String, CodingKey {
        case hostName = "host_name"
        case theme, threads, projects, agents, accounts, automations
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        hostName = c.lenient(.hostName, "")
        theme = c.optional(.theme)
        threads = c.lenient(.threads, [])
        projects = c.lenient(.projects, [])
        agents = c.lenient(.agents, [])
        accounts = c.lenient(.accounts, [])
        automations = c.lenient(.automations, [])
    }

    public init(
        hostName: String, theme: DesktopTheme? = nil, threads: [ThreadSummary] = [],
        projects: [Project] = [], agents: [AgentProfile] = [], accounts: [AccountGroup] = [],
        automations: [AutomationItem] = []
    ) {
        self.hostName = hostName
        self.theme = theme
        self.threads = threads
        self.projects = projects
        self.agents = agents
        self.accounts = accounts
        self.automations = automations
    }
}

public struct AccountGroup: Decodable, Sendable, Hashable, Identifiable {
    public var providerID: String
    public var providerName: String
    public var activeAccountID: String?
    public var accounts: [AccountInfo]

    public var id: String { providerID }

    enum CodingKeys: String, CodingKey {
        case accounts
        case providerID = "provider_id"
        case providerName = "provider_name"
        case activeAccountID = "active_account_id"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        providerID = c.lenient(.providerID, "")
        providerName = c.lenient(.providerName, providerID)
        activeAccountID = c.optional(.activeAccountID)
        accounts = c.lenient(.accounts, [])
    }
}

public struct AccountInfo: Decodable, Sendable, Hashable, Identifiable {
    public var id: String
    public var email: String
    public var plan: String?
    public var problem: String?
    public var usageNotice: String?
    public var windows: [UsageWindow]

    enum CodingKeys: String, CodingKey {
        case id, email, plan, problem, windows
        case usageNotice = "usage_notice"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = c.lenient(.id, "")
        email = c.lenient(.email, "")
        plan = c.optional(.plan)
        problem = c.optional(.problem)
        usageNotice = c.optional(.usageNotice)
        windows = c.lenient(.windows, [])
    }
}

public struct UsageWindow: Decodable, Sendable, Hashable, Identifiable {
    public var label: String
    public var usedPercent: Int
    public var resetsAtMs: Int64?

    public var id: String { label }

    enum CodingKeys: String, CodingKey {
        case label
        case usedPercent = "used_percent"
        case resetsAtMs = "resets_at_ms"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        label = c.lenient(.label, "")
        usedPercent = c.lenient(.usedPercent, 0)
        resetsAtMs = c.optional(.resetsAtMs)
    }
}

public struct AutomationItem: Decodable, Sendable, Hashable, Identifiable {
    public var id: String
    public var name: String
    public var enabled: Bool
    public var schedule: String
    public var agentID: String
    public var project: String
    public var lastStatus: String?
    public var lastRunMs: Int64?
    public var lastOutput: String?
    public var runCount: Int

    enum CodingKeys: String, CodingKey {
        case id, name, enabled, schedule, project
        case agentID = "agent_id"
        case lastStatus = "last_status"
        case lastRunMs = "last_run_ms"
        case lastOutput = "last_output"
        case runCount = "run_count"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = c.lenient(.id, "")
        name = c.lenient(.name, "")
        enabled = c.lenient(.enabled, true)
        schedule = c.lenient(.schedule, "")
        agentID = c.lenient(.agentID, "")
        project = c.lenient(.project, "")
        lastStatus = c.optional(.lastStatus)
        lastRunMs = c.optional(.lastRunMs)
        lastOutput = c.optional(.lastOutput)
        runCount = c.lenient(.runCount, 0)
    }
}

/// The inbox's groups, in the desktop's order.
public enum InboxSection: String, CaseIterable, Sendable, Identifiable {
    case needsYou = "needs_you"
    case working
    case ready
    case stopped

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .needsYou: "Needs you"
        case .working: "Working"
        case .ready: "Ready"
        case .stopped: "Stopped"
        }
    }
}

/// One agent in the inbox.
public struct ThreadSummary: Decodable, Sendable, Hashable, Identifiable {
    /// `pane_id:tab_id`.
    public var id: String
    public var title: String
    public var project: String
    public var profileId: String
    public var profileName: String
    /// `running | starting | waiting | error | idle | stopped`
    public var status: String
    /// `needs_you | working | ready | stopped`
    public var section: String
    /// `approval | question | turn` while `status` is `waiting`.
    public var waitingReason: String?
    public var needsAttention: Bool
    public var isChat: Bool
    public var acceptsReplies: Bool
    public var canStop: Bool
    public var canRestart: Bool
    public var branch: String?
    public var cwd: String?
    /// Unix epoch milliseconds when the agent entered its current status.
    public var sinceMs: Int64

    enum CodingKeys: String, CodingKey {
        case id, title, project, status, section, branch, cwd
        case profileId = "profile_id"
        case profileName = "profile_name"
        case waitingReason = "waiting_reason"
        case needsAttention = "needs_attention"
        case isChat = "is_chat"
        case acceptsReplies = "accepts_replies"
        case canStop = "can_stop"
        case canRestart = "can_restart"
        case sinceMs = "since_ms"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = c.lenient(.id, "")
        title = c.lenient(.title, "")
        project = c.lenient(.project, "")
        profileId = c.lenient(.profileId, "")
        profileName = c.lenient(.profileName, "")
        status = c.lenient(.status, "idle")
        section = c.lenient(.section, InboxSection.ready.rawValue)
        waitingReason = c.optional(.waitingReason)
        needsAttention = c.lenient(.needsAttention, false)
        isChat = c.lenient(.isChat, false)
        acceptsReplies = c.lenient(.acceptsReplies, false)
        canStop = c.lenient(.canStop, false)
        canRestart = c.lenient(.canRestart, false)
        branch = c.optional(.branch)
        cwd = c.optional(.cwd)
        sinceMs = c.lenient(.sinceMs, 0)
    }

    public init(
        id: String, title: String, project: String = "", profileId: String = "", profileName: String = "",
        status: String = "idle", section: String = InboxSection.ready.rawValue, waitingReason: String? = nil,
        needsAttention: Bool = false, isChat: Bool = true, acceptsReplies: Bool = true,
        canStop: Bool = true, canRestart: Bool = true, branch: String? = nil, cwd: String? = nil, sinceMs: Int64 = 0
    ) {
        self.id = id
        self.title = title
        self.project = project
        self.profileId = profileId
        self.profileName = profileName
        self.status = status
        self.section = section
        self.waitingReason = waitingReason
        self.needsAttention = needsAttention
        self.isChat = isChat
        self.acceptsReplies = acceptsReplies
        self.canStop = canStop
        self.canRestart = canRestart
        self.branch = branch
        self.cwd = cwd
        self.sinceMs = sinceMs
    }
}

public struct Project: Decodable, Sendable, Hashable, Identifiable {
    public var name: String
    public var path: String
    public var displayPath: String

    public var id: String { path }

    enum CodingKeys: String, CodingKey {
        case name, path
        case displayPath = "display_path"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = c.lenient(.name, "")
        path = c.lenient(.path, "")
        displayPath = c.lenient(.displayPath, path)
    }

    public init(name: String, path: String, displayPath: String) {
        self.name = name
        self.path = path
        self.displayPath = displayPath
    }
}

public struct AgentProfile: Decodable, Sendable, Hashable, Identifiable {
    public var id: String
    public var name: String
    public var defaultOptions: [ConfigOption]

    enum CodingKeys: String, CodingKey {
        case id, name
        case defaultOptions = "default_options"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = c.lenient(.id, "")
        name = c.lenient(.name, id)
        defaultOptions = c.lenient(.defaultOptions, [])
    }

    public init(id: String, name: String, defaultOptions: [ConfigOption] = []) {
        self.id = id
        self.name = name
        self.defaultOptions = defaultOptions
    }
}

/// One open conversation: `GET /api/threads/{id}`.
public struct ThreadDetail: Decodable, Sendable, Hashable {
    public var summary: ThreadSummary
    /// The transcript is still being read; `turns` arrive with a later update.
    public var loading: Bool
    /// Notices from before the first turn.
    public var preamble: [TurnItem]
    /// Turns before `turns` that the request's limit left out.
    public var earlierTurns: Int
    public var turns: [Turn]
    public var options: [ConfigOption]
    public var pendingApproval: Approval?
    public var pendingInput: UserInput?
    public var queuedPrompts: [String]
    public var subagents: [Subagent]

    enum CodingKeys: String, CodingKey {
        case summary, loading, preamble, turns, options, subagents
        case earlierTurns = "earlier_turns"
        case pendingApproval = "pending_approval"
        case pendingInput = "pending_input"
        case queuedPrompts = "queued_prompts"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        summary = try c.decode(ThreadSummary.self, forKey: .summary)
        loading = c.lenient(.loading, false)
        preamble = c.lenient(.preamble, [])
        earlierTurns = c.lenient(.earlierTurns, 0)
        turns = c.lenient(.turns, [])
        options = c.lenient(.options, [])
        pendingApproval = c.optional(.pendingApproval)
        pendingInput = c.optional(.pendingInput)
        queuedPrompts = c.lenient(.queuedPrompts, [])
        subagents = c.lenient(.subagents, [])
    }

    public init(
        summary: ThreadSummary, loading: Bool = false, preamble: [TurnItem] = [], earlierTurns: Int = 0,
        turns: [Turn] = [], options: [ConfigOption] = [], pendingApproval: Approval? = nil,
        pendingInput: UserInput? = nil, queuedPrompts: [String] = [], subagents: [Subagent] = []
    ) {
        self.summary = summary
        self.loading = loading
        self.preamble = preamble
        self.earlierTurns = earlierTurns
        self.turns = turns
        self.options = options
        self.pendingApproval = pendingApproval
        self.pendingInput = pendingInput
        self.queuedPrompts = queuedPrompts
        self.subagents = subagents
    }

    /// The turn the agent works on: the last one while it runs.
    public var activeTurn: Turn? {
        guard let last = turns.last, last.status == "running" else { return nil }
        return last
    }
}

public struct Subagent: Decodable, Sendable, Hashable, Identifiable {
    public var id: String
    public var name: String
    public var agentType: String?
    public var task: String?
    /// `running | completed | failed`
    public var state: String
    public var activity: String?
    public var steps: [String]
    public var model: String?
    public var branch: String?
    public var startedAtMs: Int64?
    public var finishedAtMs: Int64?

    enum CodingKeys: String, CodingKey {
        case id, name, task, state, activity, steps, model, branch
        case agentType = "agent_type"
        case startedAtMs = "started_at_ms"
        case finishedAtMs = "finished_at_ms"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = c.lenient(.id, "")
        name = c.lenient(.name, "")
        agentType = c.optional(.agentType)
        task = c.optional(.task)
        state = c.lenient(.state, "running")
        activity = c.optional(.activity)
        steps = c.lenient(.steps, [])
        model = c.optional(.model)
        branch = c.optional(.branch)
        startedAtMs = c.optional(.startedAtMs)
        finishedAtMs = c.optional(.finishedAtMs)
    }
}

public struct Turn: Decodable, Sendable, Hashable, Identifiable {
    public var id: String
    /// Empty for a turn whose message fell off the transcript's head.
    public var userText: String
    /// `running | completed | interrupted | failed`
    public var status: String
    public var failureMessage: String?
    public var startedAtMs: Int64?
    public var completedAtMs: Int64?
    /// Stop was pressed; the turn says "Stopping…" until it ends.
    public var stopping: Bool
    public var items: [TurnItem]

    enum CodingKeys: String, CodingKey {
        case id, status, stopping, items
        case userText = "user_text"
        case failureMessage = "failure_message"
        case startedAtMs = "started_at_ms"
        case completedAtMs = "completed_at_ms"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = c.lenient(.id, "")
        userText = c.lenient(.userText, "")
        status = c.lenient(.status, "completed")
        failureMessage = c.optional(.failureMessage)
        startedAtMs = c.optional(.startedAtMs)
        completedAtMs = c.optional(.completedAtMs)
        stopping = c.lenient(.stopping, false)
        items = c.lenient(.items, [])
    }

    public init(
        id: String, userText: String = "", status: String = "completed", failureMessage: String? = nil,
        startedAtMs: Int64? = nil, completedAtMs: Int64? = nil, stopping: Bool = false, items: [TurnItem] = []
    ) {
        self.id = id
        self.userText = userText
        self.status = status
        self.failureMessage = failureMessage
        self.startedAtMs = startedAtMs
        self.completedAtMs = completedAtMs
        self.stopping = stopping
        self.items = items
    }
}

/// One entry of a turn's activity log.
public struct TurnItem: Decodable, Sendable, Hashable, Identifiable {
    public var itemID: String
    /// The wire `kind`; with `itemID` it identifies the entry within its turn.
    public var kind: String
    /// `pending | running | completed | failed | declined | interrupted`; empty for a steer.
    public var status: String
    public var content: Content

    public var id: String { "\(kind):\(itemID)" }
    public var isActive: Bool { status == "running" || status == "pending" }

    public enum Content: Sendable, Hashable {
        case assistantMessage(text: String, isFinal: Bool)
        case reasoning(text: String)
        case command(command: String, output: String, exitCode: Int?)
        case fileChange(files: [FileChange])
        /// `category`: `read | search | subagent | other`.
        case toolCall(name: String, category: String, title: String, input: String?, output: String?)
        case webSearch(query: String)
        /// An answered approval; `decision`: `accept | accept_for_session | decline | cancel`.
        case approval(title: String, detail: String, decision: String)
        case userInput(dismissed: Bool, answers: [Answer])
        /// A message sent into the running turn.
        case steer(text: String)
        case error(message: String)
        case notice(text: String)
        /// A kind this build does not know; not drawn.
        case unknown
    }

    enum CodingKeys: String, CodingKey {
        case id, kind, status, text, command, output, files, name, category, title, input, query
        case detail, decision, dismissed, answers, message
        case isFinal = "is_final"
        case exitCode = "exit_code"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        itemID = c.lenient(.id, "")
        kind = c.lenient(.kind, "")
        status = c.lenient(.status, "")
        let text: String = c.lenient(.text, "")
        switch kind {
        case "assistant_message":
            content = .assistantMessage(text: text, isFinal: c.lenient(.isFinal, true))
        case "reasoning":
            content = .reasoning(text: text)
        case "command":
            content = .command(
                command: c.lenient(.command, ""), output: c.lenient(.output, ""), exitCode: c.optional(.exitCode))
        case "file_change":
            content = .fileChange(files: c.lenient(.files, []))
        case "tool_call":
            content = .toolCall(
                name: c.lenient(.name, ""), category: c.lenient(.category, "other"), title: c.lenient(.title, ""),
                input: c.optional(.input), output: c.optional(.output))
        case "web_search":
            content = .webSearch(query: c.lenient(.query, ""))
        case "approval":
            content = .approval(
                title: c.lenient(.title, ""), detail: c.lenient(.detail, ""), decision: c.lenient(.decision, ""))
        case "user_input":
            content = .userInput(dismissed: c.lenient(.dismissed, false), answers: c.lenient(.answers, []))
        case "steer":
            content = .steer(text: text)
        case "error":
            content = .error(message: c.lenient(.message, ""))
        case "notice":
            content = .notice(text: text)
        default:
            content = .unknown
        }
    }

    public init(id: String, kind: String, status: String = "completed", content: Content) {
        self.itemID = id
        self.kind = kind
        self.status = status
        self.content = content
    }
}

public struct FileChange: Decodable, Sendable, Hashable {
    public var path: String
    /// `add | delete | update | move`
    public var kind: String
    public var movePath: String?
    public var diff: String?
    /// `diff` is the file's whole new content (a write), not a change against the old file.
    public var isFullContent: Bool

    enum CodingKeys: String, CodingKey {
        case path, kind, diff
        case movePath = "move_path"
        case isFullContent = "is_full_content"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        path = c.lenient(.path, "")
        kind = c.lenient(.kind, "update")
        movePath = c.optional(.movePath)
        diff = c.optional(.diff)
        isFullContent = c.lenient(.isFullContent, false)
    }

    public init(path: String, kind: String, movePath: String? = nil, diff: String? = nil, isFullContent: Bool = false) {
        self.path = path
        self.kind = kind
        self.movePath = movePath
        self.diff = diff
        self.isFullContent = isFullContent
    }
}

public struct Answer: Decodable, Sendable, Hashable {
    public var question: String
    public var answer: String

    enum CodingKeys: String, CodingKey { case question, answer }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        question = c.lenient(.question, "")
        answer = c.lenient(.answer, "")
    }

    public init(question: String, answer: String) {
        self.question = question
        self.answer = answer
    }
}

/// A setting of the agent the phone can change (model, thinking level).
public struct ConfigOption: Decodable, Sendable, Hashable, Identifiable {
    public var id: String
    public var name: String
    public var currentValue: String
    public var values: [Value]

    public struct Value: Decodable, Sendable, Hashable {
        public var value: String
        public var name: String

        enum CodingKeys: String, CodingKey { case value, name }

        public init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            value = c.lenient(.value, "")
            name = c.lenient(.name, value)
        }

        public init(value: String, name: String) {
            self.value = value
            self.name = name
        }
    }

    enum CodingKeys: String, CodingKey {
        case id, name, values
        case currentValue = "current_value"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = c.lenient(.id, "")
        name = c.lenient(.name, id)
        currentValue = c.lenient(.currentValue, "")
        values = c.lenient(.values, [])
    }

    public init(id: String, name: String, currentValue: String, values: [Value]) {
        self.id = id
        self.name = name
        self.currentValue = currentValue
        self.values = values
    }

    /// The shown name of the current value.
    public var currentName: String {
        values.first { $0.value == currentValue }?.name ?? name
    }
}

/// An approval the agent waits for.
public struct Approval: Decodable, Sendable, Hashable {
    public var title: String
    /// What is being approved: the command line or the tool's title.
    public var detail: String
    /// `detail` is a command line.
    public var isCommand: Bool
    public var reason: String?
    public var options: [Option]

    public struct Option: Decodable, Sendable, Hashable, Identifiable {
        public var id: String
        public var label: String
        /// `allow_once | allow_always | reject_once | reject_always`
        public var kind: String

        public var allows: Bool { kind.hasPrefix("allow") }

        enum CodingKeys: String, CodingKey { case id, label, kind }

        public init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            id = c.lenient(.id, "")
            label = c.lenient(.label, id)
            kind = c.lenient(.kind, "")
        }

        public init(id: String, label: String, kind: String) {
            self.id = id
            self.label = label
            self.kind = kind
        }
    }

    enum CodingKeys: String, CodingKey {
        case title, detail, reason, options
        case isCommand = "is_command"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        title = c.lenient(.title, "Approval")
        detail = c.lenient(.detail, "")
        isCommand = c.lenient(.isCommand, false)
        reason = c.optional(.reason)
        options = c.lenient(.options, [])
    }

    public init(title: String, detail: String, isCommand: Bool, reason: String? = nil, options: [Option]) {
        self.title = title
        self.detail = detail
        self.isCommand = isCommand
        self.reason = reason
        self.options = options
    }

    /// The answer drawn as the primary button: allow once, else the first allowing one.
    public var primaryOption: Option? {
        options.first { $0.kind == "allow_once" } ?? options.first(where: \.allows)
    }
}

/// Questions the agent waits on.
public struct UserInput: Decodable, Sendable, Hashable {
    public var questions: [UserQuestion]

    enum CodingKeys: String, CodingKey { case questions }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        questions = c.lenient(.questions, [])
    }

    public init(questions: [UserQuestion]) {
        self.questions = questions
    }
}

public struct UserQuestion: Decodable, Sendable, Hashable, Identifiable {
    public var id: String
    /// Short chip text ("Fix approach"); may be empty.
    public var header: String
    public var prompt: String
    public var options: [Option]
    public var allowsMultiple: Bool
    /// A typed answer is allowed besides the options.
    public var allowsOther: Bool

    public struct Option: Decodable, Sendable, Hashable {
        public var label: String
        public var description: String?

        enum CodingKeys: String, CodingKey { case label, description }

        public init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            label = c.lenient(.label, "")
            description = c.optional(.description)
        }

        public init(label: String, description: String? = nil) {
            self.label = label
            self.description = description
        }
    }

    enum CodingKeys: String, CodingKey {
        case id, header, prompt, options
        case allowsMultiple = "allows_multiple"
        case allowsOther = "allows_other"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = c.lenient(.id, "")
        header = c.lenient(.header, "")
        prompt = c.lenient(.prompt, "")
        options = c.lenient(.options, [])
        allowsMultiple = c.lenient(.allowsMultiple, false)
        allowsOther = c.lenient(.allowsOther, false)
    }

    public init(
        id: String, header: String = "", prompt: String, options: [Option] = [], allowsMultiple: Bool = false,
        allowsOther: Bool = false
    ) {
        self.id = id
        self.header = header
        self.prompt = prompt
        self.options = options
        self.allowsMultiple = allowsMultiple
        self.allowsOther = allowsOther
    }

    /// A typed answer can be given: allowed besides the options, or the only way to answer.
    public var takesText: Bool { allowsOther || options.isEmpty }
}

/// What Soprano pushes over the WebSocket.
public enum ServerEvent: Decodable, Sendable {
    case snapshot(Snapshot)
    case threadUpdated(threadID: String)
    /// Sent on a quiet connection so the phone can tell it from a dead one.
    case ping
    case unknown

    enum CodingKeys: String, CodingKey {
        case type, snapshot
        case threadID = "thread_id"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch c.lenient(.type, "") {
        case "snapshot":
            guard let snapshot: Snapshot = c.optional(.snapshot) else {
                self = .unknown
                return
            }
            self = .snapshot(snapshot)
        case "thread_updated":
            self = .threadUpdated(threadID: c.lenient(.threadID, ""))
        case "ping":
            self = .ping
        default:
            self = .unknown
        }
    }
}

/// `GET /api/threads/{id}`'s answer: the conversation, or that the revision the phone sent still
/// stands.
public enum ThreadResponse: Decodable, Sendable {
    case unchanged
    case thread(rev: String, detail: ThreadDetail)

    enum CodingKeys: String, CodingKey { case unchanged, rev, thread }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        if c.lenient(.unchanged, false) {
            self = .unchanged
        } else {
            self = .thread(rev: c.lenient(.rev, ""), detail: try c.decode(ThreadDetail.self, forKey: .thread))
        }
    }
}

/// The phone's only socket message: the thread it shows (nil: the inbox).
struct WatchMessage: Encodable {
    let threadID: String?

    enum CodingKeys: String, CodingKey {
        case type
        case threadID = "thread_id"
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode("watch", forKey: .type)
        try c.encode(threadID, forKey: .threadID)
    }
}

import type { MessageKey } from "../i18n";

export type ChannelId =
  | "lark"
  | "dingtalk"
  | "qq"
  | "telegram"
  | "discord"
  | "slack"
  | "whatsapp"
  | "webhook"
  | "mattermost"
  | "nextcloud_talk"
  | "email"
  | "irc"
  | "signal"
  | "imessage";

export type ChannelGroup = "cn" | "global" | "protocol";

export type ChannelFieldKind = "text" | "secret" | "number" | "boolean" | "select" | "list";

export type ChannelFieldSpec = {
  key: string;
  kind: ChannelFieldKind;
  labelKey: MessageKey;
  hintKey?: MessageKey;
  placeholder?: string;
  required?: boolean;
  requiredWhen?: (values: Record<string, unknown>) => boolean;
  visibleWhen?: (values: Record<string, unknown>) => boolean;
  defaultValue?: string | number | boolean | string[];
  options?: { value: string; labelKey: MessageKey }[];
  min?: number;
  max?: number;
};

export type ChannelSpec = {
  name: ChannelId;
  group: ChannelGroup;
  monogram: string;
  titleKey: MessageKey;
  summaryKey: MessageKey;
  transportKey: MessageKey;
  highlightKey?: string;
  fields: ChannelFieldSpec[];
};

export type ChannelConfigEntry = {
  name: string;
  configured: boolean;
  enabled: boolean;
  restart_required: boolean;
  config: Record<string, unknown>;
  secrets: Record<string, boolean>;
};

export type ChannelsConfigResponse = {
  revision: string;
  channels: ChannelConfigEntry[];
};

export type ChannelGroupMeta = {
  id: ChannelGroup;
  labelKey: MessageKey;
};

export const CHANNEL_GROUPS: readonly ChannelGroupMeta[] = [
  { id: "cn", labelKey: "channels.group.cn" },
  { id: "global", labelKey: "channels.group.global" },
  { id: "protocol", labelKey: "channels.group.protocol" },
] as const;

export const CHANNEL_SPECS: readonly ChannelSpec[] = [
  // ── China Workplace & Social ──────────────────────────────────────
  {
    name: "lark",
    group: "cn",
    monogram: "FS",
    titleKey: "channels.platform.lark.title",
    summaryKey: "channels.platform.lark.summary",
    transportKey: "channels.transport.websocket",
    highlightKey: "app_id",
    fields: [
      {
        key: "app_id",
        kind: "text",
        labelKey: "channels.field.appId",
        placeholder: "cli_a1b2c3d4e5f6",
        required: true,
      },
      {
        key: "app_secret",
        kind: "secret",
        labelKey: "channels.field.appSecret",
        required: true,
      },
      {
        key: "use_feishu",
        kind: "boolean",
        labelKey: "channels.field.useFeishu",
        defaultValue: true,
      },
      {
        key: "receive_mode",
        kind: "select",
        labelKey: "channels.field.receiveMode",
        defaultValue: "websocket",
        options: [
          { value: "websocket", labelKey: "channels.modeWebsocket" },
          { value: "webhook", labelKey: "channels.modeWebhook" },
        ],
      },
      {
        key: "port",
        kind: "number",
        labelKey: "channels.field.port",
        placeholder: "8081",
        min: 1,
        max: 65535,
        visibleWhen: (v) => v.receive_mode === "webhook",
        requiredWhen: (v) => v.receive_mode === "webhook",
      },
      {
        key: "verification_token",
        kind: "secret",
        labelKey: "channels.field.verificationToken",
        visibleWhen: (v) => v.receive_mode === "webhook",
        requiredWhen: (v) => v.receive_mode === "webhook",
      },
      {
        key: "encrypt_key",
        kind: "secret",
        labelKey: "channels.field.encryptKey",
      },
      {
        key: "allowed_users",
        kind: "list",
        labelKey: "channels.field.allowedUsers",
        hintKey: "channels.listHint",
        placeholder: "*",
        defaultValue: ["*"],
      },
      {
        key: "mention_only",
        kind: "boolean",
        labelKey: "channels.field.mentionOnly",
        defaultValue: false,
      },
    ],
  },
  {
    name: "dingtalk",
    group: "cn",
    monogram: "DT",
    titleKey: "channels.platform.dingtalk.title",
    summaryKey: "channels.platform.dingtalk.summary",
    transportKey: "channels.transport.websocket",
    highlightKey: "client_id",
    fields: [
      {
        key: "client_id",
        kind: "text",
        labelKey: "channels.field.clientId",
        placeholder: "dingxxxxxxxx",
        required: true,
      },
      {
        key: "client_secret",
        kind: "secret",
        labelKey: "channels.field.clientSecret",
        required: true,
      },
      {
        key: "allowed_users",
        kind: "list",
        labelKey: "channels.field.allowedUsers",
        hintKey: "channels.listHint",
        placeholder: "*",
        defaultValue: ["*"],
      },
      {
        key: "mention_only",
        kind: "boolean",
        labelKey: "channels.field.mentionOnly",
        defaultValue: false,
      },
    ],
  },
  {
    name: "qq",
    group: "cn",
    monogram: "QQ",
    titleKey: "channels.platform.qq.title",
    summaryKey: "channels.platform.qq.summary",
    transportKey: "channels.transport.websocket",
    highlightKey: "app_id",
    fields: [
      {
        key: "app_id",
        kind: "text",
        labelKey: "channels.field.appId",
        placeholder: "102000000",
        required: true,
      },
      {
        key: "app_secret",
        kind: "secret",
        labelKey: "channels.field.appSecret",
        required: true,
      },
      {
        key: "allowed_users",
        kind: "list",
        labelKey: "channels.field.allowedUsers",
        hintKey: "channels.listHint",
        placeholder: "*",
        defaultValue: ["*"],
      },
      {
        key: "mention_only",
        kind: "boolean",
        labelKey: "channels.field.mentionOnly",
        defaultValue: false,
      },
    ],
  },

  // ── Global IM ─────────────────────────────────────────────────────
  {
    name: "telegram",
    group: "global",
    monogram: "TG",
    titleKey: "channels.platform.telegram.title",
    summaryKey: "channels.platform.telegram.summary",
    transportKey: "channels.transport.botApi",
    fields: [
      {
        key: "bot_token",
        kind: "secret",
        labelKey: "channels.field.botToken",
        placeholder: "123456:ABC-DEF…",
        required: true,
      },
      {
        key: "allowed_users",
        kind: "list",
        labelKey: "channels.field.allowedUsers",
        hintKey: "channels.listHint",
        placeholder: "*",
        defaultValue: ["*"],
      },
      {
        key: "stream_mode",
        kind: "select",
        labelKey: "channels.field.streamMode",
        defaultValue: "off",
        options: [
          { value: "off", labelKey: "channels.streamOff" },
          { value: "partial", labelKey: "channels.streamPartial" },
        ],
      },
      {
        key: "mention_only",
        kind: "boolean",
        labelKey: "channels.field.mentionOnly",
        defaultValue: false,
      },
      {
        key: "interrupt_on_new_message",
        kind: "boolean",
        labelKey: "channels.field.interruptOnNew",
        defaultValue: false,
      },
    ],
  },
  {
    name: "discord",
    group: "global",
    monogram: "DC",
    titleKey: "channels.platform.discord.title",
    summaryKey: "channels.platform.discord.summary",
    transportKey: "channels.transport.websocket",
    highlightKey: "guild_id",
    fields: [
      {
        key: "bot_token",
        kind: "secret",
        labelKey: "channels.field.botToken",
        required: true,
      },
      {
        key: "guild_id",
        kind: "text",
        labelKey: "channels.field.guildId",
        placeholder: "123456789012345678",
      },
      {
        key: "allowed_users",
        kind: "list",
        labelKey: "channels.field.allowedUsers",
        hintKey: "channels.listHint",
        placeholder: "*",
        defaultValue: ["*"],
      },
      {
        key: "mention_only",
        kind: "boolean",
        labelKey: "channels.field.mentionOnly",
        defaultValue: false,
      },
      {
        key: "listen_to_bots",
        kind: "boolean",
        labelKey: "channels.field.listenToBots",
        defaultValue: false,
      },
    ],
  },
  {
    name: "slack",
    group: "global",
    monogram: "SL",
    titleKey: "channels.platform.slack.title",
    summaryKey: "channels.platform.slack.summary",
    transportKey: "channels.transport.socket",
    highlightKey: "channel_id",
    fields: [
      {
        key: "bot_token",
        kind: "secret",
        labelKey: "channels.field.botToken",
        placeholder: "xoxb-…",
        required: true,
      },
      {
        key: "app_token",
        kind: "secret",
        labelKey: "channels.field.appToken",
        placeholder: "xapp-…",
      },
      {
        key: "channel_id",
        kind: "text",
        labelKey: "channels.field.channelId",
        placeholder: "C0123456789",
      },
      {
        key: "allowed_users",
        kind: "list",
        labelKey: "channels.field.allowedUsers",
        hintKey: "channels.listHint",
        placeholder: "*",
        defaultValue: ["*"],
      },
      {
        key: "mention_only",
        kind: "boolean",
        labelKey: "channels.field.mentionOnly",
        defaultValue: false,
      },
    ],
  },
  {
    name: "whatsapp",
    group: "global",
    monogram: "WA",
    titleKey: "channels.platform.whatsapp.title",
    summaryKey: "channels.platform.whatsapp.summary",
    transportKey: "channels.transport.cloudWeb",
    highlightKey: "phone_number_id",
    fields: [
      {
        key: "access_token",
        kind: "secret",
        labelKey: "channels.field.accessToken",
      },
      {
        key: "phone_number_id",
        kind: "text",
        labelKey: "channels.field.phoneNumberId",
        placeholder: "100123456789012",
      },
      {
        key: "verify_token",
        kind: "secret",
        labelKey: "channels.field.verifyToken",
      },
      {
        key: "app_secret",
        kind: "secret",
        labelKey: "channels.field.appSecret",
      },
      {
        key: "allowed_numbers",
        kind: "list",
        labelKey: "channels.field.allowedNumbers",
        hintKey: "channels.listHint",
        placeholder: "*",
        defaultValue: ["*"],
      },
      {
        key: "session_path",
        kind: "text",
        labelKey: "channels.field.sessionPath",
        placeholder: "/path/to/whatsapp-session.db",
      },
      {
        key: "pair_phone",
        kind: "text",
        labelKey: "channels.field.pairPhone",
        placeholder: "15551234567",
      },
      {
        key: "mention_only",
        kind: "boolean",
        labelKey: "channels.field.mentionOnly",
        defaultValue: false,
      },
    ],
  },

  // ── Self-Hosted & Protocols ───────────────────────────────────────
  {
    name: "webhook",
    group: "protocol",
    monogram: "WH",
    titleKey: "channels.platform.webhook.title",
    summaryKey: "channels.platform.webhook.summary",
    transportKey: "channels.transport.webhook",
    highlightKey: "port",
    fields: [
      {
        key: "port",
        kind: "number",
        labelKey: "channels.field.port",
        placeholder: "8787",
        defaultValue: 8787,
        required: true,
        min: 1,
        max: 65535,
      },
      {
        key: "secret",
        kind: "secret",
        labelKey: "channels.field.secret",
      },
    ],
  },
  {
    name: "mattermost",
    group: "protocol",
    monogram: "MM",
    titleKey: "channels.platform.mattermost.title",
    summaryKey: "channels.platform.mattermost.summary",
    transportKey: "channels.transport.botApi",
    highlightKey: "url",
    fields: [
      {
        key: "url",
        kind: "text",
        labelKey: "channels.field.url",
        placeholder: "https://mattermost.example.com",
        required: true,
      },
      {
        key: "bot_token",
        kind: "secret",
        labelKey: "channels.field.botToken",
        required: true,
      },
      {
        key: "channel_id",
        kind: "text",
        labelKey: "channels.field.channelId",
      },
      {
        key: "allowed_users",
        kind: "list",
        labelKey: "channels.field.allowedUsers",
        hintKey: "channels.listHint",
        placeholder: "*",
        defaultValue: ["*"],
      },
      {
        key: "thread_replies",
        kind: "boolean",
        labelKey: "channels.field.threadReplies",
        defaultValue: true,
      },
      {
        key: "mention_only",
        kind: "boolean",
        labelKey: "channels.field.mentionOnly",
        defaultValue: false,
      },
    ],
  },
  {
    name: "nextcloud_talk",
    group: "protocol",
    monogram: "NC",
    titleKey: "channels.platform.nextcloud_talk.title",
    summaryKey: "channels.platform.nextcloud_talk.summary",
    transportKey: "channels.transport.webhook",
    highlightKey: "base_url",
    fields: [
      {
        key: "base_url",
        kind: "text",
        labelKey: "channels.field.baseUrl",
        placeholder: "https://cloud.example.com",
        required: true,
      },
      {
        key: "app_token",
        kind: "secret",
        labelKey: "channels.field.appToken",
        required: true,
      },
      {
        key: "webhook_secret",
        kind: "secret",
        labelKey: "channels.field.webhookSecret",
      },
      {
        key: "allowed_users",
        kind: "list",
        labelKey: "channels.field.allowedUsers",
        hintKey: "channels.listHint",
        placeholder: "*",
        defaultValue: ["*"],
      },
      {
        key: "mention_only",
        kind: "boolean",
        labelKey: "channels.field.mentionOnly",
        defaultValue: false,
      },
    ],
  },
  {
    name: "email",
    group: "protocol",
    monogram: "EM",
    titleKey: "channels.platform.email.title",
    summaryKey: "channels.platform.email.summary",
    transportKey: "channels.transport.imapSmtp",
    highlightKey: "from_address",
    fields: [
      {
        key: "imap_host",
        kind: "text",
        labelKey: "channels.field.imapHost",
        placeholder: "imap.example.com",
        required: true,
      },
      {
        key: "imap_port",
        kind: "number",
        labelKey: "channels.field.imapPort",
        placeholder: "993",
        defaultValue: 993,
        required: true,
        min: 1,
        max: 65535,
      },
      {
        key: "smtp_host",
        kind: "text",
        labelKey: "channels.field.smtpHost",
        placeholder: "smtp.example.com",
        required: true,
      },
      {
        key: "smtp_port",
        kind: "number",
        labelKey: "channels.field.smtpPort",
        placeholder: "587",
        defaultValue: 587,
        required: true,
        min: 1,
        max: 65535,
      },
      {
        key: "smtp_tls",
        kind: "boolean",
        labelKey: "channels.field.smtpTls",
        defaultValue: true,
      },
      {
        key: "username",
        kind: "text",
        labelKey: "channels.field.username",
        placeholder: "bot@example.com",
        required: true,
      },
      {
        key: "password",
        kind: "secret",
        labelKey: "channels.field.password",
        required: true,
      },
      {
        key: "from_address",
        kind: "text",
        labelKey: "channels.field.fromAddress",
        placeholder: "bot@example.com",
        required: true,
      },
      {
        key: "allowed_senders",
        kind: "list",
        labelKey: "channels.field.allowedSenders",
        hintKey: "channels.listHint",
        placeholder: "*",
        defaultValue: ["*"],
      },
    ],
  },
  {
    name: "irc",
    group: "protocol",
    monogram: "IR",
    titleKey: "channels.platform.irc.title",
    summaryKey: "channels.platform.irc.summary",
    transportKey: "channels.transport.ircTls",
    highlightKey: "server",
    fields: [
      {
        key: "server",
        kind: "text",
        labelKey: "channels.field.server",
        placeholder: "irc.libera.chat",
        required: true,
      },
      {
        key: "port",
        kind: "number",
        labelKey: "channels.field.port",
        placeholder: "6697",
        defaultValue: 6697,
        required: true,
        min: 1,
        max: 65535,
      },
      {
        key: "nickname",
        kind: "text",
        labelKey: "channels.field.nickname",
        placeholder: "prx-bot",
        required: true,
      },
      {
        key: "username",
        kind: "text",
        labelKey: "channels.field.username",
        placeholder: "prx-bot",
      },
      {
        key: "channels",
        kind: "list",
        labelKey: "channels.field.channels",
        hintKey: "channels.listHint",
        placeholder: "#general, #ops",
        defaultValue: [],
      },
      {
        key: "allowed_users",
        kind: "list",
        labelKey: "channels.field.allowedUsers",
        hintKey: "channels.listHint",
        placeholder: "*",
        defaultValue: ["*"],
      },
      {
        key: "server_password",
        kind: "secret",
        labelKey: "channels.field.serverPassword",
      },
      {
        key: "nickserv_password",
        kind: "secret",
        labelKey: "channels.field.nickservPassword",
      },
      {
        key: "sasl_password",
        kind: "secret",
        labelKey: "channels.field.saslPassword",
      },
      {
        key: "mention_only",
        kind: "boolean",
        labelKey: "channels.field.mentionOnly",
        defaultValue: false,
      },
    ],
  },
  {
    name: "signal",
    group: "protocol",
    monogram: "SG",
    titleKey: "channels.platform.signal.title",
    summaryKey: "channels.platform.signal.summary",
    transportKey: "channels.transport.restNative",
    highlightKey: "account",
    fields: [
      {
        key: "account",
        kind: "text",
        labelKey: "channels.field.account",
        placeholder: "+15551234567",
        required: true,
      },
      {
        key: "http_url",
        kind: "text",
        labelKey: "channels.field.httpUrl",
        placeholder: "http://127.0.0.1:16866",
        defaultValue: "http://127.0.0.1:16866",
        required: true,
      },
      {
        key: "mode",
        kind: "select",
        labelKey: "channels.field.mode",
        defaultValue: "rest",
        options: [
          { value: "rest", labelKey: "channels.modeRest" },
          { value: "native", labelKey: "channels.modeNative" },
        ],
      },
      {
        key: "allowed_from",
        kind: "list",
        labelKey: "channels.field.allowedFrom",
        hintKey: "channels.listHint",
        placeholder: "*",
        defaultValue: ["*"],
      },
      {
        key: "mention_only",
        kind: "boolean",
        labelKey: "channels.field.mentionOnly",
        defaultValue: false,
      },
    ],
  },
  {
    name: "imessage",
    group: "protocol",
    monogram: "iM",
    titleKey: "channels.platform.imessage.title",
    summaryKey: "channels.platform.imessage.summary",
    transportKey: "channels.transport.local",
    fields: [
      {
        key: "allowed_contacts",
        kind: "list",
        labelKey: "channels.field.allowedContacts",
        hintKey: "channels.listHint",
        placeholder: "+15551234567, user@icloud.com",
        defaultValue: ["*"],
      },
      {
        key: "mention_only",
        kind: "boolean",
        labelKey: "channels.field.mentionOnly",
        defaultValue: false,
      },
    ],
  },
] as const;

export function parseListInput(raw: string): string[] {
  return raw
    .split(/[,\n]+/)
    .map((item) => item.trim())
    .filter(Boolean);
}

export function formatListInput(value: unknown): string {
  if (!Array.isArray(value)) return "";
  return value
    .map((item) => (typeof item === "string" ? item.trim() : String(item)))
    .filter(Boolean)
    .join(", ");
}

export function buildInitialFormValues(
  spec: ChannelSpec,
  entry?: ChannelConfigEntry,
): Record<string, unknown> {
  const existing = entry?.configured ? (entry.config ?? {}) : {};
  const values: Record<string, unknown> = {};

  for (const field of spec.fields) {
    if (field.kind === "secret") {
      // Never pre-populate secret inputs; blank means preserve existing secret.
      values[field.key] = "";
      continue;
    }
    const serverVal = existing[field.key];
    if (field.kind === "boolean") {
      values[field.key] =
        typeof serverVal === "boolean" ? serverVal : Boolean(field.defaultValue ?? false);
      continue;
    }
    if (field.kind === "list") {
      if (Array.isArray(serverVal)) {
        values[field.key] = formatListInput(serverVal);
      } else if (Array.isArray(field.defaultValue)) {
        values[field.key] = formatListInput(field.defaultValue);
      } else {
        values[field.key] = "";
      }
      continue;
    }
    if (field.kind === "number") {
      if (typeof serverVal === "number" && Number.isFinite(serverVal)) {
        values[field.key] = String(serverVal);
      } else if (typeof field.defaultValue === "number") {
        values[field.key] = String(field.defaultValue);
      } else {
        values[field.key] = "";
      }
      continue;
    }
    if (typeof serverVal === "string" && serverVal.length > 0) {
      values[field.key] = serverVal;
    } else if (typeof field.defaultValue === "string") {
      values[field.key] = field.defaultValue;
    } else {
      values[field.key] = "";
    }
  }

  return values;
}

export function isFieldVisible(field: ChannelFieldSpec, values: Record<string, unknown>): boolean {
  return field.visibleWhen ? field.visibleWhen(values) : true;
}

export function isFieldRequired(
  field: ChannelFieldSpec,
  values: Record<string, unknown>,
  existingSecrets: Record<string, boolean>,
): boolean {
  if (!isFieldVisible(field, values)) return false;
  const baseRequired = Boolean(field.required || field.requiredWhen?.(values));
  if (!baseRequired) return false;
  if (field.kind === "secret" && existingSecrets[field.key]) return false;
  return true;
}

export function serializeChannelPayload(
  spec: ChannelSpec,
  values: Record<string, unknown>,
  entry?: ChannelConfigEntry,
): Record<string, unknown> {
  // Start from existing non-secret fields so advanced TOML keys not shown in the form are preserved.
  const payload: Record<string, unknown> = entry?.configured ? { ...(entry.config ?? {}) } : {};

  for (const field of spec.fields) {
    const visible = isFieldVisible(field, values);
    const raw = values[field.key];

    if (field.kind === "secret") {
      const trimmed = typeof raw === "string" ? raw.trim() : "";
      if (visible && trimmed.length > 0) {
        payload[field.key] = trimmed;
      } else {
        delete payload[field.key];
      }
      continue;
    }

    if (!visible) {
      if (!field.required) {
        payload[field.key] = null;
      }
      continue;
    }

    if (field.kind === "boolean") {
      payload[field.key] = Boolean(raw);
      continue;
    }

    if (field.kind === "list") {
      payload[field.key] = typeof raw === "string" ? parseListInput(raw) : [];
      continue;
    }

    if (field.kind === "number") {
      const str = typeof raw === "string" ? raw.trim() : String(raw ?? "").trim();
      if (!str) {
        if (!field.required) payload[field.key] = null;
      } else {
        const parsed = Number.parseInt(str, 10);
        if (Number.isFinite(parsed)) {
          payload[field.key] = parsed;
        }
      }
      continue;
    }

    const str = typeof raw === "string" ? raw.trim() : String(raw ?? "").trim();
    if (str.length > 0) {
      payload[field.key] = str;
    } else if (!field.required) {
      payload[field.key] = null;
    }
  }

  return payload;
}

export function channelHighlightText(
  spec: ChannelSpec,
  entry?: ChannelConfigEntry,
): string | undefined {
  if (!entry?.configured || !spec.highlightKey) return undefined;
  const val = entry.config?.[spec.highlightKey];
  if (typeof val === "string" && val.trim()) return val.trim();
  if (typeof val === "number" && Number.isFinite(val)) return `:${val}`;
  return undefined;
}

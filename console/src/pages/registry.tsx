import {
  Activity,
  BookOpen,
  Boxes,
  Clock,
  Coins,
  Cpu,
  Database,
  LayoutDashboard,
  MessageSquare,
  Network,
  Palette,
  Plug,
  ScrollText,
  Server,
  Settings,
  Store,
  Terminal,
  Users,
  Workflow,
} from "lucide";
import type { MessageKey } from "../i18n";
export const groups = [
  {
    label: "group.ai",
    pages: [
      ["chat", MessageSquare],
      ["agents", Users],
      ["prompts", BookOpen],
      ["skills", Boxes],
      ["memory", Database],
    ],
  },
  {
    label: "group.control",
    pages: [
      ["overview", LayoutDashboard],
      ["sessions", MessageSquare],
      ["terminals", Terminal],
      ["channels", Network],
      ["runtime", Activity],
      ["approvals", Activity],
    ],
  },
  {
    label: "group.automation",
    pages: [
      ["xin", Workflow],
      ["schedules", Clock],
      ["hooks", Workflow],
      ["decision-engine", Activity],
    ],
  },
  {
    label: "group.system",
    pages: [
      ["providers", Server],
      ["models", Cpu],
      ["routing", Network],
      ["mcp", Boxes],
      ["plugins", Boxes],
      ["config", Settings],
      ["changes", ScrollText],
      ["cost", Coins],
      ["logs", ScrollText],
    ],
  },
  {
    label: "group.ecosystem",
    pages: [
      ["connectors", Plug],
      ["market", Store],
      ["diy", Palette],
    ],
  },
] as const;
export const pages = groups.flatMap((group) =>
  group.pages.map(([id, icon]) => ({ path: `/${id}`, id, icon, label: `nav.${id}` as MessageKey })),
);
export function pageFor(path: string) {
  return pages.find((page) => page.path === (path.startsWith("/chat/") ? "/chat" : path));
}

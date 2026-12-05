import { createRouter, useNavigate } from "@solidjs/router";
import { diyProfile } from "./diy/store";
import { pages } from "./pages/registry";
import { Shell } from "./pages/shell";
import { SignIn } from "./pages/sign-in";

function Panel() {
  return null;
}
function Fallback() {
  const target = diyProfile().default_route || "/overview";
  useNavigate()(target.startsWith("/") ? target : "/overview", { replace: true });
  return null;
}
export const Router = createRouter({
  routes: [
    { path: "/sign-in", component: SignIn },
    {
      path: "/",
      component: Shell,
      children: [
        { path: "/", component: Panel },
        ...pages.map((p) => ({ path: p.path, component: Panel })),
        { path: "/chat/:sessionId", component: Panel },
        { path: "/plugin/:id", component: Panel },
      ],
    },
    { path: "*404", component: Fallback },
  ],
});

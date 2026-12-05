import { render } from "@solidjs/web";
import { ToastRegion } from "./components/ui/toast";
import { applyLocale } from "./i18n";
import { applyTheme } from "./pages/preferences";
import { Router } from "./routes";
import "./styles.css";

applyLocale();
applyTheme();
const root = document.getElementById("root");
if (root)
  render(
    () => (
      <Router>
        {(props) => (
          <>
            {props.children}
            <ToastRegion />
          </>
        )}
      </Router>
    ),
    root,
  );

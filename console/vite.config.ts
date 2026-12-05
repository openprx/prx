import tailwindcss from "@tailwindcss/vite";
import { defineConfig } from "vite";
import solid from "vite-plugin-solid";
export default defineConfig({
  plugins: [solid(), tailwindcss()],
  build: { emptyOutDir: false },
  server: {
    fs: { allow: [".."] },
    proxy: { "/api": { target: "http://localhost:8080", ws: true } },
  },
});

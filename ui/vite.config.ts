import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Tauri 开发时用它固定的端口，且不要清屏（否则会把 Rust 侧日志刷掉）
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: { port: 1420, strictPort: true },
  build: { target: "chrome105", sourcemap: false },
});

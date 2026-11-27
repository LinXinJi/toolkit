import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Tauri 开发时用它固定的端口，且不要清屏（否则会把 Rust 侧日志刷掉）
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  // 必须显式绑 127.0.0.1：Node 17+ 里 host 默认 'localhost' 会优先解析成 ::1，
  // 只监听 IPv6 时 WebView2 连 127.0.0.1 会被拒绝
  server: { host: "127.0.0.1", port: 1420, strictPort: true },
  build: { target: "chrome105", sourcemap: false },
});

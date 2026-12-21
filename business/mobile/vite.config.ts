import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";

// Tauri 2 移动端 / 桌面端外壳：devUrl 固定 5180，构建产物落到 ../dist。
// H5 预览（浏览器）下 `/api` 依旧代理到业务平台 127.0.0.1:3100。
export default defineConfig({
  plugins: [vue()],
  resolve: {
    alias: {
      "@": new URL("./src/", import.meta.url).pathname
    }
  },
  clearScreen: false,
  server: {
    port: 5180,
    strictPort: true,
    host: "0.0.0.0",
    proxy: {
      "/api": {
        target: "http://127.0.0.1:3100",
        changeOrigin: true,
        ws: true
      }
    }
  },
  build: {
    target: "es2021",
    outDir: "dist",
    emptyOutDir: true,
    chunkSizeWarningLimit: 900
  }
});

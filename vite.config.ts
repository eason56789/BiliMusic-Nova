import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
import { resolve } from 'path'

// Tauri 前端构建:与 electron.vite.config.ts 的 renderer 段保持同构
// (root/alias/publicDir 一致,保证 src/renderer 源码在两个宿主下零差异)
export default defineConfig({
  // vite dev server 常驻;Tauri 窗口关闭不退出 dev 进程
  clearScreen: false,
  root: resolve(__dirname, 'src/renderer'),
  publicDir: 'public',
  base: './',
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: {
      '@shared': resolve(__dirname, 'src/shared'),
      '@renderer': resolve(__dirname, 'src/renderer/src')
    }
  },
  build: {
    outDir: resolve(__dirname, 'dist'),
    emptyOutDir: true,
    target: 'chrome130'
  },
  server: {
    port: 5173,
    strictPort: true
  }
})

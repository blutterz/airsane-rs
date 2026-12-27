import { defineConfig } from "vite";
import vue from '@vitejs/plugin-vue'
import vuetify from 'vite-plugin-vuetify'
import path from "path";
import VueI18nPlugin from '@intlify/unplugin-vue-i18n/vite'
import packageJson from './package.json' with { type: 'json' };

// https://vitejs.dev/config/
export default defineConfig({
  base: '',
  server: {
    proxy: (() => {
      // Dev-only: `UI_API=http://<box>:8090 npm run dev` points the page at a daemon that is
      // already running, so the front end can be looked at without scanservjs's node server.
      const api = process.env.UI_API ?? 'http://localhost:8080';
      return { '/api': api, '/api-docs': api };
    })()
  },
  plugins: [
    vue(),
    vuetify(),
    VueI18nPlugin({
      include: [path.resolve(import.meta.dirname, './src/locales/**')],
      compositionOnly: false
    }),
  ],
  resolve: {
    alias: {
      "@": path.resolve(import.meta.dirname, "./src"),
    },
  },
  css: {
    preprocessorOptions: {
      scss: {
        quietDeps: true
      },
    }
  },
  define: {
    __PACKAGE_VERSION__: JSON.stringify(packageJson.version)
  },
});

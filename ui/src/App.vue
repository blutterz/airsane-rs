<template>
  <v-app>
    <transition name="fade">
      <div v-if="maskRef" id="mask">
        <div style="position: absolute; top: 49%; left: 49%">
          <v-progress-circular indeterminate color="primary" />
        </div>
      </div>
    </transition>

    <navigation :app-color="appColor" />

    <v-main>
      <v-container fluid>
        <router-view v-slot="{ Component }" @mask="mask" @notify="notify">
          <transition name="fade" mode="out-in" :duration="150">
            <component :is="Component" />
          </transition>
        </router-view>
      </v-container>
    </v-main>
  </v-app>
</template>

<script>

import Constants from './classes/constants';
import ManifestBuilder from './classes/manifest-builder';
import Storage from './classes/storage';
import Navigation from './components/Navigation.vue';
import { useTheme } from 'vuetify';

const storage = Storage.instance();

// `$t` walks vue-i18n's region-stripped chain, so zh-CN reads zh.json; `te` does not, and
// every option list that guards a translation with `te` (filters, modes, sources, rotations)
// falls back to the raw SANE name. A Chinese Windows browser hands us navigator zh-CN, so the
// locale is pinned to a code we ship a file for before anything asks it.
function resolveLocale(candidate) {
  const parts = (candidate || '').split(/[-_]/);
  while (parts.length) {
    const code = parts.join('-');
    if (Constants.Locales.includes(code)) {
      return code;
    }
    parts.pop();
  }
  return 'en';
}

export default {
  name: 'App',
  components: {
    Navigation,
  },
  inject: ['toastr'],

  setup() {
    const vuetifyTheme = useTheme();
    let theme = storage.settings.theme;
    if (theme === Constants.Themes.System) {
      theme = window.matchMedia('(prefers-color-scheme: dark)').matches
        ? Constants.Themes.Dark
        : Constants.Themes.Light;
    }
    vuetifyTheme.change(theme);
    // The status page the daemon writes has no settings of its own and no script to read
    // localStorage with, so the resolved theme travels to it the only way a server-rendered
    // page can see it: a cookie. `theme` is light or dark here, never `system`, because the
    // branch above has already asked the browser. `crates/airsane-escl/src/status.rs:decide`.
    document.cookie = `airsand-theme=${theme}; path=/; max-age=31536000; samesite=lax`;
    const manifest = ManifestBuilder.create()
      .withDark(theme === Constants.Themes.Dark)
      .withStorage(storage)
      .build();

    const element = document.createElement('link');
    element.setAttribute('rel', 'manifest');
    element.setAttribute('href', `data:manifest+json,${encodeURIComponent(JSON.stringify(manifest))}`);
    document.querySelector('head').appendChild(element);
  },

  data() {
    return {
      maskRef: 0,
      appColor: storage.settings.appColor
    };
  },

  beforeMount() {
    const locale = resolveLocale(new URLSearchParams(window.location.search).get('locale')
      || storage.settings.locale
      || navigator.languages[0]);
    const settings = storage.settings;
    settings.locale = locale;
    storage.settings = settings;
  },

  mounted() {
    this.$vuetify.rtl = Constants.RtlLocales.includes(storage.settings.locale);
    this.$i18n.locale = storage.settings.locale;

    // The initial navigation is still in flight when mounted runs, so `$route.matched` is
    // empty for every deep link and a refresh on /#/files landed on /scan.
    this.$router.isReady().then(() => {
      if (this.$route.matched.length === 0) {
        this.$router.replace('/scan');
      }
    });
  },

  methods: {
    mask(add) {
      this.maskRef += add;
    },

    notify(notification) {
      const types = {
        's': 'success',
        'i': 'info',
        'e': 'error'
      };

      const timeout = notification.type === 'e' ? 10000 : 2000;
      const message = {
        type: types[notification.type],
        position: 'toast-bottom-right',
        msg: notification.message,
        timeout: timeout,
        progressbar: false
      };
      this.$toastr.Add(message);
    }
  }
};
</script>

<style>

input[type=number]::-webkit-inner-spin-button, 
input[type=number]::-webkit-outer-spin-button { 
  -webkit-appearance: none; 
  margin: 0; 
}

input[type=number] {
  appearance: textfield;
}

.fade-enter-active, .fade-leave-active {
  transition: opacity .5s;
}
.fade-enter, .fade-leave-to {
  opacity: 0;
}

#mask {
  position: fixed;
  width: 100%;
  height: 100%;
  background: rgba(0,0,0,.4);
  top: 0;
  left: 0;
  z-index: 10000;
}
</style>

<template>
  <div>
    <v-app-bar class="elevation-0" :color="appColor" app>
      <v-app-bar-nav-icon @click.stop="drawer = !drawer" />
      <v-toolbar-title class="unselectable">{{ $t('global.application-name') }}</v-toolbar-title>
      <v-spacer />
      <v-toolbar-items class="d-none d-md-block">
        <v-btn class="transparent" elevation="0" @click="go('/scan')"><v-icon class="mr-2" :icon="mdiCamera" />{{ $t('navigation.scan') }}</v-btn>
        <v-btn class="transparent" elevation="0" @click="go('/files')"><v-icon class="mr-2" :icon="mdiFileDocumentMultiple" />{{ $t('navigation.files') }}</v-btn>
        <v-btn class="transparent" elevation="0" @click="go('/settings')"><v-icon class="mr-2" :icon="mdiCog" />{{ $t('navigation.settings') }}</v-btn>
        <v-btn class="transparent" elevation="0" @click="go('/about')"><v-icon class="mr-2" :icon="mdiInformation" />{{ $t('navigation.about') }}</v-btn>
      </v-toolbar-items>
    </v-app-bar>

    <v-navigation-drawer v-model="drawer" class="elevation-0" app temporary>
      <v-list nav>
        <v-list-item :title="$t('navigation.scan')" @click="go('/scan')">
          <template #prepend>
            <v-icon :icon="mdiCamera" />
          </template>
        </v-list-item>

        <v-list-item :title="$t('navigation.files')" @click="go('/files')">
          <template #prepend>
            <v-icon :icon="mdiFileDocumentMultiple" />
          </template>
        </v-list-item>

        <v-list-item :title="$t('navigation.settings')" @click="go('/settings')">
          <template #prepend>
            <v-icon :icon="mdiCog" />
          </template>
        </v-list-item>

        <v-list-item :title="$t('navigation.about')" @click="go('/about')">
          <template #prepend>
            <v-icon :icon="mdiInformation" />
          </template>
        </v-list-item>

        <v-list-item :title="$t('navigation.status')" @click="toStatus">
          <template #prepend>
            <v-icon :icon="mdiMonitorDashboard" />
          </template>
        </v-list-item>

        <v-divider />

        <v-list-item>
          <v-list-item-title class="unselectable">{{ $t('navigation.version') }} {{ version }}</v-list-item-title>
          <template #prepend>
            <v-icon :icon="mdiTools" />
          </template>
        </v-list-item>
      </v-list>

      <template #append>
        <div class="d-flex flex-row pa-4 text-caption">
          <div class="ml-auto text-right">
            <div>&copy; 2026 blutter &middot; MIT</div>
            <div class="text-medium-emphasis">UI &copy; 2016 - {{ new Date().getFullYear() }} Sam Strachan</div>
          </div>
        </div>
      </template>
    </v-navigation-drawer>
  </div>
</template>

<script>
import Common from '../classes/common';
import Constants from '../classes/constants';
import { mdiCamera, mdiCog, mdiFileDocumentMultiple, mdiInformation, mdiMonitorDashboard, mdiTools } from '@mdi/js';
export default {
  name: 'Navigation',

  props: {
    appColor: {
      type: String,
      default: 'accent-4'
    }
  },

  setup() {
    return {
      mdiCamera,
      mdiCog,
      mdiFileDocumentMultiple,
      mdiInformation,
      mdiMonitorDashboard,
      mdiTools
    };
  },

  data() {
    return {
      drawer: false,
      version: Constants.Version
    };
  },

  // The drawer said 3.3.0 for as long as it has existed: that is the version of the front end
  // this was vendored from, not of anything on the box. The daemon publishes its own number on
  // /api/v1/context, so ask it and keep the build's version only as the fallback.
  mounted() {
    Common.fetch('api/v1/context').then((context) => {
      const daemon = (context.version || '').replace(/^airsand\s+/, '');
      if (daemon) {
        this.version = daemon;
      }
    }).catch(() => {});
  },

  methods: {
    go(location) {
      if (this.$route.path !== location) {
        this.$router.push(location);
      }
    },

    // /status is the daemon's own server-rendered page rather than a route of this shell, so it
    // has to be a real navigation. Relative on purpose: hash routing leaves the document path at
    // the shell's own directory, and the theme cookie App.vue sets is scoped to path=/.
    toStatus() {
      window.location.href = 'status';
    }
  }
};
</script>

<style>
.unselectable {
  -moz-user-select: none;
  -webkit-user-select: none;
  -ms-user-select: none;
  user-select: none;
}
</style>

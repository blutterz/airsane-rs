<template>
  <div>
    <div class="text-h5">{{ $t('global.application-name') }}</div>
    <div v-if="daemon" class="text-caption">{{ daemon }}</div>
    <div class="text-body-1 mb-4">
      {{ $t('about.main') }}
    </div>

    <div class="text-body-1 mb-4">
      {{ $t('about.issue') }}
      <a class="text-link" target="_blank" href="https://github.com/blutterz/airsane-rs">https://github.com/blutterz/airsane-rs</a>
    </div>

    <div class="text-body-1 mb-4">
      <div>{{ $t('about.credit') }}</div>
      <div>&#183; <a class="text-link" target="_blank" href="https://github.com/sbs20/scanservjs">scanservjs</a> &#8212; {{ $t('about.credit-ui') }}</div>
      <div>&#183; <a class="text-link" target="_blank" href="https://github.com/SimulPiscator/AirSane">AirSane</a> &#8212; {{ $t('about.credit-idea') }}</div>
    </div>

    <div class="text-caption mb-1">&copy; 2026 blutter &middot; MIT</div>
    <div class="text-caption mb-4">UI &copy; 2016 - {{ new Date().getFullYear() }} Sam Strachan &middot; GPL-2.0</div>

    <v-btn @click="showSystemInfo">{{ $t('about.system-info') }}</v-btn>

    <v-dialog v-model="systemInfoDialog" aria-role="dialog" max-width="480" aria-modal @keydown.stop="_onKeys">
      <v-card>
        <v-card-title>
          {{ $t('about.system-info') }}
        </v-card-title>
        <v-card-text>
          <pre class="text-caption text-medium-emphasis">{{ systemInfo }}</pre>
        </v-card-text>
      </v-card>
    </v-dialog>
  </div>
</template>

<script>
import Common from '../classes/common';
import Constants from '../classes/constants';

export default {
  name: 'About',

  emits: ['mask', 'notify'],

  data() {
    return {
      daemon: null,
      systemInfo: null,
      systemInfoDialog: false
    };
  },

  mounted() {
    Common.fetch('api/v1/context').then(context => {
      this.daemon = context.version;
    }).catch(() => {
      // The caption is the daemon's own string; without it the page says nothing rather
      // than falling back to the front end's version, which is a different number.
    });
  },

  methods: {
    _onKeys(event) {
      if (event.keyCode === Constants.Keys.enter) {
        this.ok();
      }
    },

    showSystemInfo() {
      this.$emit('mask', 1);
      Common.fetch('api/v1/system').then(data => {
        this.systemInfoDialog = true;
        this.systemInfo = data;
        this.$emit('mask', -1);
      }).catch(error => {
        this.$emit('notify', { type: 'e', message: error });
        this.$emit('mask', -1);
      });
    }
  }
};
</script>

<style>

</style>

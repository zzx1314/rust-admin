<script setup lang="ts">
import { ref } from "vue";
import { useRoute, useRouter } from "vue-router";
import AppIcon from "@/components/AppIcon.vue";
import { showToast } from "@/api/http";
import { useAuthStore } from "@/stores/auth";
import { apiBaseUrl, setStoredApiBase } from "@/utils/runtime";

const auth = useAuthStore();
const router = useRouter();
const route = useRoute();

const username = ref("");
const password = ref("");
const loading = ref(false);
const showServer = ref(false);
const server = ref(apiBaseUrl());

async function submit() {
  if (!username.value.trim() || !password.value) {
    showToast("请输入用户名和密码", "warn");
    return;
  }
  loading.value = true;
  try {
    setStoredApiBase(server.value);
    auth.apiBase = apiBaseUrl();
    await auth.login(username.value.trim(), password.value);
    showToast("登录成功", "success");
    const redirect =
      typeof route.query.redirect === "string" && route.query.redirect.startsWith("/")
        ? route.query.redirect
        : "/dashboard";
    router.replace(redirect);
  } catch {
    /* 错误由 http 拦截器提示 */
  } finally {
    loading.value = false;
  }
}
</script>

<template>
  <div class="login-page">
    <div class="login-brand-wrap">
      <div class="login-brand">
        <div class="brand-logo"><AppIcon name="dog" :size="26" /></div>
        <div>
          <b>RoboDog OPS</b>
          <span>机器狗巡检业务平台 · 移动端</span>
        </div>
      </div>
    </div>

    <form class="login-card" @submit.prevent="submit">
      <h2>登录移动控制台</h2>
      <p class="hint">使用中台账号登录；登录后只看到自己管辖的设备与巡检数据。</p>

      <div class="field">
        <label for="login-user">用户名</label>
        <input
          id="login-user"
          v-model="username"
          placeholder="请输入用户名"
          autocomplete="username"
          enterkeyhint="next"
        />
      </div>
      <div class="field">
        <label for="login-pass">密码</label>
        <input
          id="login-pass"
          v-model="password"
          type="password"
          placeholder="请输入密码"
          autocomplete="current-password"
          enterkeyhint="go"
        />
      </div>

      <div class="field">
        <button
          class="btn plain sm"
          type="button"
          style="padding: 0; height: 28px"
          @click="showServer = !showServer"
        >
          <AppIcon name="settings" :size="14" />
          服务器地址{{ showServer ? "（收起）" : "（Tauri 打包需填写）" }}
        </button>
        <div v-if="showServer" style="margin-top: 6px">
          <input v-model="server" placeholder="https://host:3443/api 或 http://127.0.0.1:3100/api" />
          <div class="small muted" style="margin-top: 4px">
            浏览器 dev 下默认同源 <code>/api</code>（Vite 代理到 127.0.0.1:3100）
          </div>
        </div>
      </div>

      <button class="btn primary" type="submit" :disabled="loading" style="width: 100%; margin-top: 16px">
        <AppIcon name="shield" :size="16" />
        {{ loading ? "正在登录…" : "进入控制台" }}
      </button>
    </form>
  </div>
</template>

import type { MemberQueue, MemberStatus } from "@/lib/member-types";

export const queue = (over: Partial<MemberQueue> = {}): MemberQueue => ({ pending: 0, held: 0, last_sent_at: null, last_error: null, last_error_at: null, items: [], ...over });

export const status = (over: Partial<MemberStatus> = {}): MemberStatus => ({
  site_base: "https://yohaneowo.com",
  admin_base: "https://admin.yohaneowo.com",
  admin_base_saved: false,
  admin_fixed: true,
  admin_rebind: false,
  logged_in: false,
  login_pending: false,
  token_hint: null,
  token_set: null,
  label: null,
  local_test: false,
  display_name: null,
  member_trakt: null,
  local_trakt: null,
  notify: null,
  notify_note: null,
  account: null,
  error: null,
  error_code: null,
  queue: queue(),
  ...over,
});

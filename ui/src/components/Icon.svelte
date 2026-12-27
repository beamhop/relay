<script module lang="ts">
  // 20×20, stroked
  const paths = {
    dashboard: "M3 13a7 7 0 0 1 14 0M10 13l3.2-4M3 16h14",
    live: "M2 11a4 4 0 0 1 8 0a3 3 0 0 1 6 0M17.5 11h.01",
    users: "M7.5 9.5a3 3 0 1 0 0-6 3 3 0 0 0 0 6M2 16.5c0-3 2.4-4.8 5.5-4.8s5.5 1.8 5.5 4.8M13 4a3 3 0 0 1 0 5.3M15 12.3c1.8.7 3 2.2 3 4.2",
    admins: "M10 2.5l6 2v5c0 4-2.6 6.7-6 8-3.4-1.3-6-4-6-8v-5zM7.5 9.8l1.9 1.9 3.3-3.5",
    invites: "M2.5 7V4.5h15V7a3 3 0 0 0 0 6v2.5h-15V13a3 3 0 0 0 0-6M12 5v2M12 9v2M12 13v2",
    ip: "M10 17.5a7.5 7.5 0 1 0 0-15 7.5 7.5 0 0 0 0 15M4.7 4.7l10.6 10.6",
    content: "M5 2.5h7l3.5 3.5v11.5H5zM7.5 9h5.5M7.5 12.5h5.5",
    reports: "M4.5 17.5v-15M4.5 3.5h10l-2 3.5 2 3.5h-10",
    media: "M2.5 4h15v12h-15zM2.5 13.5l4-4 3.5 3.5 2.5-2.5 5 4.5M13.5 7.5h.01",
    groups: "M3 3.5h9v7H7l-2.5 2.2v-2.2H3zM8.5 13h4.5l2.5 2.2V13H17V6.5h-2.5",
    settings: "M3 5.5h8M15 5.5h2M13 3.5v4M3 10h2M9 10h8M7 8v4M3 14.5h8M15 14.5h2M13 12.5v4",
    plugins: "M8 3v4M12 3v4M5.5 7h9v3a4.5 4.5 0 0 1-9 0zM10 14.5V17.5",
    audit: "M4 3h12v14H4zM7 7h6M7 10h6M7 13h3.5",
    system: "M3 4h14v5H3zM3 11h14v5H3zM6 6.5h.01M6 13.5h.01",
    storage: "M3.5 5.2c0-1.5 2.9-2.7 6.5-2.7s6.5 1.2 6.5 2.7-2.9 2.7-6.5 2.7-6.5-1.2-6.5-2.7M3.5 5.2v9.6c0 1.5 2.9 2.7 6.5 2.7s6.5-1.2 6.5-2.7V5.2M3.5 10c0 1.5 2.9 2.7 6.5 2.7s6.5-1.2 6.5-2.7",
    info: "M10 17.5a7.5 7.5 0 1 0 0-15 7.5 7.5 0 0 0 0 15M10 9.2V14M10 6.3h.01",
    agents: "M4 7.5h12v8.5H4zM10 7.5V4M10 4h.01M7.5 11v1.5M12.5 11v1.5M2 10.5v2.5M18 10.5v2.5",
    account: "M10 10a3.5 3.5 0 1 0 0-7 3.5 3.5 0 0 0 0 7M3.5 17c0-3 2.9-5 6.5-5s6.5 2 6.5 5",
    search: "M9 15A6 6 0 1 0 9 3a6 6 0 0 0 0 12M13.5 13.5l4 4",
    more: "M4.5 10h.01M10 10h.01M15.5 10h.01",
    menu: "M3 5.5h14M3 10h14M3 14.5h14",
    close: "M5 5l10 10M15 5L5 15",
    plus: "M10 4v12M4 10h12",
    minus: "M4 10h12",
    trash: "M3.5 5.5h13M8 5.5V3h4v2.5M5 5.5l.8 11.5h8.4L15 5.5M8.5 8.5v5.5M11.5 8.5v5.5",
    copy: "M7 7h10v10H7zM13 7V3H3v10h4",
    check: "M4 10.5l4 4 8-9",
    back: "M12 4l-6 6 6 6",
    next: "M8 4l6 6-6 6",
    filter: "M3 5h14M6 10h8M8.5 15h3",
    upload: "M10 13V3.5M6 7l4-4 4 4M3.5 13v3.5h13V13",
    download: "M10 3.5V13M6 9l4 4 4-4M3.5 13v3.5h13V13",
    pause: "M7 4v12M13 4v12",
    play: "M6 4l10 6-10 6z",
    lock: "M4.5 9h11v8h-11zM7 9V6.5a3 3 0 0 1 6 0V9",
    warn: "M10 3l8 14H2zM10 8.5v3.5M10 14.5h.01",
    out: "M8 3.5H3.5v13H8M12 6l4 4-4 4M7.5 10H16",
    qr: "M3 3h5v5H3zM12 3h5v5h-5zM3 12h5v5H3zM12 12h2v2h-2zM15.5 15.5h1.5v1.5h-1.5z",
    file: "M5 2.5h7l3.5 3.5v11.5H5zM12 2.5V6h3.5",
    video: "M2.5 5h10v10h-10zM12.5 9l5-3v8l-5-3",
    audio: "M7 15V4.5l9-2V13M7 15a2.2 2.2 0 1 1-4.4 0 2.2 2.2 0 0 1 4.4 0M16 13a2.2 2.2 0 1 1-4.4 0 2.2 2.2 0 0 1 4.4 0",
    reload: "M16 10a6 6 0 1 1-1.8-4.3M16.5 3v3.5H13",
  };
  export type IconName = keyof typeof paths;
</script>

<script lang="ts">
  let { name, size = 18 }: { name: IconName; size?: number } = $props();
</script>

<svg width={size} height={size} viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width={name === "more" ? 2.6 : 1.5} stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" style="flex:none"><path d={paths[name]} /></svg>

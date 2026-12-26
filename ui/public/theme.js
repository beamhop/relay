// runs before the first paint so a chosen theme doesn't flash
try {
  var t = localStorage.getItem("beamhop:theme");
  if (t === "light" || t === "dark") document.documentElement.dataset.theme = t;
} catch (e) {}

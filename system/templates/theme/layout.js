// Default desktop layout of the look-and-feel package (ADR-012), run by
// Plasma the first time a user's desktop starts. Generated values (@...@)
// are filled in by scripts/theme.py from product/product.toml.
//
// Top bar: app menu, Ask button in the middle, status icons and clock.
// Bottom: a floating dock of pinned and running apps.

var top = new Panel;
top.location = "top";
top.height = 2 * Math.ceil(gridUnit * 1.8 / 2);

var menu = top.addWidget("org.kde.plasma.kickoff");
menu.currentConfigGroup = ["General"];
menu.writeConfig("icon", "@ICON@");

top.addWidget("org.kde.plasma.panelspacer");
top.addWidget("@ASK_APPLET@");
top.addWidget("org.kde.plasma.panelspacer");
top.addWidget("org.kde.plasma.systemtray");
var clock = top.addWidget("org.kde.plasma.digitalclock");
clock.currentConfigGroup = ["Appearance"];
clock.writeConfig("showDate", true);
clock.writeConfig("dateDisplayFormat", 1); // beside the time

var dock = new Panel;
dock.location = "bottom";
dock.height = 2 * Math.ceil(gridUnit * 3 / 2);
dock.floating = true;
dock.lengthMode = "fit";
dock.alignment = "center";

var tasks = dock.addWidget("org.kde.plasma.icontasks");
tasks.currentConfigGroup = ["General"];
tasks.writeConfig("launchers", [@LAUNCHERS@]);

var desktops = desktopsForActivity(currentActivity());
for (var i = 0; i < desktops.length; i++) {
    desktops[i].wallpaperPlugin = "@WALLPAPER_PLUGIN@";
}

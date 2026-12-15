/*
 * Live lightning wallpaper (ADR-012). Generated values (@...@) are filled in
 * by scripts/theme.py from product/product.toml.
 *
 * A still storm image with lit bolts that flash now and then. The storm stops
 * while a maximized or full-screen window covers the desktop, when the user
 * turns it off, and when animations are switched off in System Settings.
 */
import QtQuick
import org.kde.plasma.plasmoid
import org.kde.kirigami as Kirigami
import org.kde.taskmanager as TaskManager

WallpaperItem {
    id: root

    // Windows on this desktop that hide the wallpaper completely.
    property int coveringWindows: 0
    readonly property bool storming: root.configuration.Animate
        && coveringWindows === 0
        && Kirigami.Units.longDuration > 1

    function recount() {
        let n = 0;
        for (let i = 0; i < windows.count; ++i) {
            const w = windows.itemAt(i);
            if (w && w.covers) {
                n += 1;
            }
        }
        coveringWindows = n;
    }

    Repeater {
        id: windows
        model: TaskManager.TasksModel {
            groupMode: TaskManager.TasksModel.GroupDisabled
            filterByCurrentVirtualDesktop: true
            filterMinimized: true
            filterHidden: true
        }
        delegate: Item {
            readonly property bool covers: model.IsMaximized === true || model.IsFullScreen === true
            onCoversChanged: root.recount()
            Component.onCompleted: root.recount()
            Component.onDestruction: Qt.callLater(root.recount)
        }
    }

    readonly property size imageSize: Qt.size(root.width * Screen.devicePixelRatio, root.height * Screen.devicePixelRatio)

    Rectangle {
        anchors.fill: parent
        color: "@BACKGROUND@"
    }
    Image {
        anchors.fill: parent
        source: Qt.resolvedUrl("../images/still.png")
        fillMode: Image.PreserveAspectCrop
        sourceSize: root.imageSize
        asynchronous: true
    }
    Image {
        id: boltA
        anchors.fill: parent
        source: Qt.resolvedUrl("../images/bolt-a.png")
        fillMode: Image.PreserveAspectCrop
        sourceSize: root.imageSize
        asynchronous: true
        opacity: 0
    }
    Image {
        id: boltB
        anchors.fill: parent
        source: Qt.resolvedUrl("../images/bolt-b.png")
        fillMode: Image.PreserveAspectCrop
        sourceSize: root.imageSize
        asynchronous: true
        opacity: 0
    }
    // The sky lights up a little with each strike.
    Rectangle {
        id: flash
        anchors.fill: parent
        color: "@GLOW@"
        opacity: 0
    }

    component Strike: SequentialAnimation {
        id: strike
        property Item bolt
        // Flicker in, hold, flicker, fade out: about a second in all.
        ParallelAnimation {
            NumberAnimation { target: strike.bolt; property: "opacity"; to: 1; duration: 40 }
            NumberAnimation { target: flash; property: "opacity"; to: 0.07; duration: 40 }
        }
        PauseAnimation { duration: 90 }
        ParallelAnimation {
            NumberAnimation { target: strike.bolt; property: "opacity"; to: 0.25; duration: 60 }
            NumberAnimation { target: flash; property: "opacity"; to: 0; duration: 60 }
        }
        ParallelAnimation {
            NumberAnimation { target: strike.bolt; property: "opacity"; to: 1; duration: 30 }
            NumberAnimation { target: flash; property: "opacity"; to: 0.05; duration: 30 }
        }
        PauseAnimation { duration: 120 }
        ParallelAnimation {
            NumberAnimation { target: strike.bolt; property: "opacity"; to: 0; duration: 700; easing.type: Easing.OutCubic }
            NumberAnimation { target: flash; property: "opacity"; to: 0; duration: 300 }
        }
    }
    Strike { id: strikeA; bolt: boltA }
    Strike { id: strikeB; bolt: boltB }

    Timer {
        id: storm
        running: root.storming
        repeat: true
        // First strike soon after login, then every 6 to 16 seconds.
        interval: 2500
        onTriggered: {
            interval = 6000 + Math.floor(Math.random() * 10000);
            (Math.random() < 0.65 ? strikeA : strikeB).restart();
        }
    }

    onStormingChanged: {
        if (!storming) {
            strikeA.stop();
            strikeB.stop();
            boltA.opacity = 0;
            boltB.opacity = 0;
            flash.opacity = 0;
        }
    }
}

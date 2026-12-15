/*
 * Settings page of the live lightning wallpaper (ADR-012).
 */
import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.kirigami as Kirigami

Kirigami.FormLayout {
    id: root

    property alias cfg_Animate: animate.checked

    QQC2.CheckBox {
        id: animate
        Kirigami.FormData.label: i18nc("@label", "Lightning:")
        text: i18nc("@option:check", "Flash lightning now and then")
    }
    QQC2.Label {
        Layout.maximumWidth: Kirigami.Units.gridUnit * 24
        wrapMode: Text.WordWrap
        opacity: 0.7
        text: i18nc("@info", "The storm pauses while a maximized or full-screen window covers the desktop, and when animations are turned off.")
    }
}

/*
 * Ask button for the top bar (ADR-008, ADR-012): a pill that opens the Ask
 * bar, the same as pressing its shortcut. Generated values (@...@) are filled
 * in by scripts/theme.py from product/product.toml.
 *
 * It starts the Ask bar's desktop entry through Plasma's application
 * launcher (the "apps" data engine): no command line is run.
 */
import QtQuick
import QtQuick.Layouts
import org.kde.plasma.plasmoid
import org.kde.plasma.core as PlasmaCore
import org.kde.plasma.plasma5support as P5Support
import org.kde.kirigami as Kirigami

PlasmoidItem {
    id: root

    readonly property string askEntry: "@ASK_ENTRY@"
    readonly property color accent: "@ACCENT@"

    preferredRepresentation: fullRepresentation
    Plasmoid.backgroundHints: PlasmaCore.Types.NoBackground
    Plasmoid.icon: "@ICON@"
    toolTipMainText: "@LABEL@"
    toolTipSubText: "@SHORTCUT@"

    P5Support.DataSource {
        id: apps
        engine: "apps"
    }

    function openAskBar() {
        const service = apps.serviceForSource(root.askEntry);
        if (!service) {
            console.warn("Ask button: no application entry", root.askEntry);
            return;
        }
        service.startOperationCall(service.operationDescription("launch"));
    }

    fullRepresentation: Item {
        readonly property bool vertical: Plasmoid.formFactor === PlasmaCore.Types.Vertical
        Layout.minimumWidth: vertical ? Kirigami.Units.iconSizes.medium : pill.implicitWidth
        Layout.preferredWidth: Layout.minimumWidth
        Layout.minimumHeight: Kirigami.Units.iconSizes.small
        Layout.fillHeight: !vertical

        Rectangle {
            id: pill
            anchors.centerIn: parent
            height: Math.min(parent.height - Kirigami.Units.smallSpacing, Kirigami.Units.gridUnit * 1.6)
            implicitWidth: row.implicitWidth + Kirigami.Units.largeSpacing * 2
            width: parent.vertical ? height : implicitWidth
            radius: height / 2
            color: Qt.rgba(root.accent.r, root.accent.g, root.accent.b, mouse.containsMouse ? 0.32 : 0.16)
            border.width: 1
            border.color: Qt.rgba(root.accent.r, root.accent.g, root.accent.b, mouse.containsMouse || mouse.activeFocus ? 0.95 : 0.6)

            Behavior on color { ColorAnimation { duration: Kirigami.Units.shortDuration } }

            RowLayout {
                id: row
                anchors.centerIn: parent
                spacing: Kirigami.Units.smallSpacing * 2

                Kirigami.Icon {
                    source: "@ICON@"
                    Layout.preferredWidth: Kirigami.Units.iconSizes.small
                    Layout.preferredHeight: Kirigami.Units.iconSizes.small
                }
                Text {
                    visible: !pill.parent.vertical
                    text: "@LABEL@"
                    color: "@TEXT@"
                    font.weight: Font.Medium
                }
                Text {
                    visible: !pill.parent.vertical
                    text: "@SHORTCUT@"
                    color: "@TEXT_DIM@"
                    font.family: "@MONO_FONT@"
                    font.pointSize: Kirigami.Theme.smallFont.pointSize
                }
            }

            MouseArea {
                id: mouse
                anchors.fill: parent
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                activeFocusOnTab: true
                Accessible.role: Accessible.Button
                Accessible.name: "@LABEL@"
                onClicked: root.openAskBar()
                Keys.onReturnPressed: root.openAskBar()
                Keys.onSpacePressed: root.openAskBar()
            }
        }
    }
}

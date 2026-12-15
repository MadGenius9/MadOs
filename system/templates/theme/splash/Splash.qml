/*
 * Login splash (ADR-012): the logo in the dark, lit by a flash of lightning.
 * Generated values (@...@) are filled in by scripts/theme.py.
 */
import QtQuick
import org.kde.kirigami as Kirigami

Rectangle {
    id: root
    color: "@BACKGROUND@"

    property int stage

    onStageChanged: {
        if (stage == 2) {
            intro.running = true;
        }
    }

    Image {
        anchors.fill: parent
        source: "images/still.png"
        fillMode: Image.PreserveAspectCrop
        sourceSize: Qt.size(root.width, root.height)
        asynchronous: true
        opacity: 0.6
    }

    Item {
        id: content
        anchors.fill: parent
        opacity: 0

        Image {
            id: logo
            readonly property real size: Kirigami.Units.gridUnit * 6
            anchors.centerIn: parent
            asynchronous: true
            source: "images/logo.svg"
            sourceSize.width: size
            sourceSize.height: size
        }

        // A thin line of light under the logo that sweeps while Plasma starts.
        Item {
            id: track
            anchors.top: logo.bottom
            anchors.topMargin: Kirigami.Units.gridUnit * 2
            anchors.horizontalCenter: parent.horizontalCenter
            width: Kirigami.Units.gridUnit * 10
            height: 2
            clip: true

            Rectangle {
                anchors.fill: parent
                color: "@BORDER@"
            }
            Rectangle {
                id: spark
                width: parent.width / 3
                height: parent.height
                gradient: Gradient {
                    orientation: Gradient.Horizontal
                    GradientStop { position: 0; color: "transparent" }
                    GradientStop { position: 0.5; color: "@GLOW@" }
                    GradientStop { position: 1; color: "transparent" }
                }
                NumberAnimation on x {
                    from: -spark.width
                    to: track.width
                    duration: 1400
                    loops: Animation.Infinite
                    running: Kirigami.Units.longDuration > 1
                }
            }
        }
    }

    // One flash of the sky as the splash appears.
    Rectangle {
        id: flash
        anchors.fill: parent
        color: "@GLOW@"
        opacity: 0
    }

    ParallelAnimation {
        id: intro
        OpacityAnimator {
            target: content
            from: 0
            to: 1
            duration: Kirigami.Units.veryLongDuration * 2
            easing.type: Easing.InOutQuad
        }
        SequentialAnimation {
            OpacityAnimator { target: flash; from: 0; to: 0.12; duration: 60 }
            OpacityAnimator { target: flash; from: 0.12; to: 0; duration: 500 }
        }
    }
}

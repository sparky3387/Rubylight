# Android touch gyro aim (Nightjar #433)

A player can turn the phone for fine camera corrections while continuing to drag, move and fire. The modern Android Look Mouse or Look Stick inspector owns this choice. One Look zone per layout can opt in, always during play or while any selected custom button is physically down. Choosing another zone transfers ownership. A latched action or delayed release cannot keep aim active. Sensitivity starts at 100%, acceleration starts off and vertical direction follows the zone. Sampling costs power and main-thread deliveries only while aiming.

## Layout and compatibility

Keep the existing orientation keys, presets and layout history. When only the other orientation exists, borrow the controls with gyro off. Off writes exactly the existing tokens and JSON. An enabled zone reserves the indicator opacity at index 14 (empty for inherit) and adds a versioned field at 15 with explicit mode, sensitivity, acceleration and button IDs. Validate after loading buttons. Ambiguity, malformed options, missing references or losing the last selected button turn aim off. Deletion removes references before ID reuse. Copy, undo and comparison include the choice. Older readers ignore the tail and may drop it on save. Reverting the Android changes restores the old behavior.

This is Android touch input only. No global setting, host change, new permission, feature negotiation, wire format, shared desktop decision or additional controller. Saved layouts travel through the existing layout codec. Preset transfer, backup and Files remain separate work.

## Input and lifetime

- The stream activity supplies current play and input eligibility. The modern overlay owns activation, button contacts and teardown. No motion is a finger, click or tap. Mouse deltas integrate screen-relative yaw and pitch over sensor time with fractional carry into the game pointer sink. Stick deflection uses angular speed, positive up, in a separate LayoutGamepad slot after both actions of all custom buttons. The strongest vector wins on the on-screen player.
- The Android adapter registers on the stream's MotionSensorThread. Copy sample values and timestamp immediately. Only the main thread touches layout state and sinks. Check listener identity, current permission and freshness again at delivery. Reset on rotation, invalid data and gaps. A 100 ms timeout centers the gyro slot even if events cease. Request 100 Hz, with the existing game-rate fallback. At 100% sensitivity the initial linear gain is 1,000 screen pixels per radian or full stick at two radians per second.
- Controller motion retains priority. Observe successful forwarding registrations for the device gyro, including fallback and USB, independently of physical pad sensors and acceleration. Suspend local aim and explain why. Explain missing or failed sensors too. Never change host demand. Avoid holding a sensor lock while dispatching UI work.
- Losing play, focus, grab, permission or visibility, entering PiP, menus or editing, changing layouts and ending the connection invalidate pending work, release the gyro contribution and clear holds. Resume starts fresh. A replacement stream or another device uses its own sensor, layout and grants. No PC state to restore.

## Verification

Run the Android JVM suite, localization and architecture checks. Cover exact legacy and enabled layouts, invalid and duplicate data, edits and undo, multi-touch holds, rate and rotation transforms, stale samples, lifecycle, forwarding and independent stick arbitration. The integrator reviews the combined Android and preset changes. Before release check direction, gain, power and latency on phones and tablets, rotation in both landscapes, menus, reconnect, controller fallback and mixed touch play. No hardware measurements underpin the initial opt-in gain.

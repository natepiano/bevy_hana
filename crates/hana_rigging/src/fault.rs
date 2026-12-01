use std::fmt::Display;
use std::fmt::Formatter;
use std::fmt::Result as FormatResult;

use bevy::prelude::Reflect;
use thiserror::Error;

/// What the kernel does about a device failure during apply, decided by its class alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ApplyFailureDisposition {
    /// Reconciliation re-answers without retry pacing, spending retry budget, or counting a
    /// failure.
    Reconsider,
    /// Retry behind the pacing gate without counting a failure against the device.
    AwaitClearance(ClearanceWaitBound),
    /// Count the failure, pace the retry, and surface the fault.
    Fault,
    /// End driver work without scheduling another apply.
    Stop(DriverStopReason),
}

/// Whether a clearance wait counts against the role's waiting bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClearanceWaitBound {
    /// Another application holds the device until that application releases it, so reaching
    /// the retry instant is the next retry, not a stall.
    ExemptWhileHeldElsewhere,
    /// Hana's own hold or a platform block. Reaching the retry instant crosses the bound.
    Enforced,
}

/// Why a driver failure ends apply work without retrying.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriverStopReason {
    /// The operator cancelled or revoked permission and must explicitly request recovery.
    Cancelled {
        /// Provider detail identifying the cancellation.
        detail: String,
    },
    /// No person has given consent for this operation yet. This is a normal state, not a
    /// fault: an explicit request that carries consent starts the operation.
    ConsentRequired {
        /// Provider detail naming the consent the operation waits for.
        detail: String,
    },
    /// The driver cannot perform this operation on the current platform.
    Unsupported {
        /// Provider-supplied text naming the unsupported platform contract.
        detail: String,
    },
}

/// The class a driver assigns to a device-access failure at the moment and place it happens.
///
/// A backend knows why its own call refused long before the detail string reaches the kernel, and
/// that knowledge is what [`DeviceAccessClass`] carries. Pairing one with the provider detail
/// builds the matching [`DeviceAccessError`], so retry policy never has to read message text to
/// recover a class the failing call already knew.
///
/// Unlike [`DeviceAccessError`], this enum is closed: every producer states one of these classes,
/// and adding a class must break each site that maps one rather than silently falling to a
/// wildcard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceAccessClass {
    /// The operator cancelled or revoked this operation.
    Cancelled,
    /// No person has given consent for this operation yet.
    ConsentRequired,
    /// Another owner holds exclusive access to the device.
    Contended,
    /// The operating system or device policy refuses access.
    Blocked,
    /// The device is not reachable for the authorized operation.
    Absent,
    /// The device opened but never delivered its first datum.
    Unresponsive,
    /// Hana still holds this device from its own earlier open, which has not returned yet.
    Releasing,
    /// Communication with the device or its provider failed outside the other classes.
    Transport,
    /// The current platform has no implementation that can perform this operation.
    Unsupported,
}

impl DeviceAccessClass {
    /// Returns the display message for this class.
    const fn display_message(self) -> &'static str {
        match self {
            Self::Cancelled => "permission was cancelled or revoked",
            Self::ConsentRequired => "waiting for consent",
            Self::Contended => "device busy",
            Self::Blocked => "device access was refused",
            Self::Absent => "device is unreachable",
            Self::Unresponsive => "device opened but sent nothing",
            Self::Releasing => "Hana still holds the device from an earlier open",
            Self::Transport => "device communication failed",
            Self::Unsupported => "this platform cannot perform the operation",
        }
    }
}

/// Formats a device error with its provider detail.
pub(crate) struct DeviceAccessText<'a> {
    class:  DeviceAccessClass,
    detail: &'a str,
}

impl<'a> DeviceAccessText<'a> {
    pub(crate) const fn new(class: DeviceAccessClass, detail: &'a str) -> Self {
        Self { class, detail }
    }
}

impl Display for DeviceAccessText<'_> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FormatResult {
        write!(
            formatter,
            "{}: {}",
            self.class.display_message(),
            self.detail
        )
    }
}

/// A classified device-access failure from discovery, capture, apply, or an established session.
///
/// [`DeviceAccessError`] keeps the kernel-readable class separate from the provider detail, so
/// retry policy can distinguish a contended camera from a transport failure without discarding
/// the operating-system message needed for diagnostics.
///
/// New hardware can bring failure classifications this crate cannot enumerate in advance, so
/// downstream matches must carry a wildcard arm and adding a variant must not be a breaking change.
#[derive(Clone, Debug, Eq, Error, PartialEq, Reflect)]
#[error("{}", self.text())]
#[non_exhaustive]
pub enum DeviceAccessError {
    /// The operator cancelled or revoked this operation; only explicit recovery may resume it.
    Cancelled {
        /// Provider detail identifying the cancelled consent or closed session.
        detail: String,
    },
    /// No person has given consent for this operation yet, such as a screen capture that no
    /// monitor choice and no saved grant permit. This is a normal state, not a fault.
    ConsentRequired {
        /// Provider detail naming the consent the operation waits for.
        detail: String,
    },
    /// Another owner holds exclusive access, such as a camera open by a video-conferencing
    /// application.
    Contended {
        /// Provider-supplied text that identifies the contending operation or platform response.
        detail: String,
    },
    /// The operating system or device policy refuses access, such as a USB accessory denied by a
    /// platform permission gate.
    Blocked {
        /// Provider-supplied text that identifies the permission or policy response.
        detail: String,
    },
    /// The device is not reachable for the authorized operation, such as a disconnected display.
    Absent {
        /// Provider-supplied text that identifies the departure or missing-device response.
        detail: String,
    },
    /// The device opened but never delivered its first datum, such as a camera that accepts the
    /// open and then starves its capture queue.
    Unresponsive {
        /// Provider-supplied text that identifies the wait that expired without a datum.
        detail: String,
    },
    /// Hana's own earlier open of this device has not returned from the driver yet, so the device
    /// is held by this process rather than by another application.
    Releasing {
        /// Provider-supplied text that identifies the earlier open still holding the device.
        detail: String,
    },
    /// Communication with the device or its provider failed for a reason outside the other
    /// access classes, such as a HID transport error.
    Transport {
        /// Provider-supplied text that identifies the transport or protocol response.
        detail: String,
    },
    /// The current platform has no implementation that can perform this operation.
    Unsupported {
        /// Provider-supplied text naming the unsupported platform contract.
        detail: String,
    },
}

impl From<(DeviceAccessClass, String)> for DeviceAccessError {
    /// Builds the error a driver reports from the class its failing call knew and the provider
    /// detail it carried out.
    fn from((class, detail): (DeviceAccessClass, String)) -> Self {
        match class {
            DeviceAccessClass::Cancelled => Self::Cancelled { detail },
            DeviceAccessClass::ConsentRequired => Self::ConsentRequired { detail },
            DeviceAccessClass::Contended => Self::Contended { detail },
            DeviceAccessClass::Blocked => Self::Blocked { detail },
            DeviceAccessClass::Absent => Self::Absent { detail },
            DeviceAccessClass::Unresponsive => Self::Unresponsive { detail },
            DeviceAccessClass::Releasing => Self::Releasing { detail },
            DeviceAccessClass::Transport => Self::Transport { detail },
            DeviceAccessClass::Unsupported => Self::Unsupported { detail },
        }
    }
}

impl DeviceAccessError {
    fn text(&self) -> DeviceAccessText<'_> {
        DeviceAccessText::new(self.access_class(), self.detail())
    }

    /// Report the class this failure was given where it happened.
    ///
    /// This is the inverse of the `From<(DeviceAccessClass, String)>` conversion, for a caller
    /// holding the error that needs the class it was built from.
    #[must_use]
    pub const fn access_class(&self) -> DeviceAccessClass {
        match self {
            Self::Cancelled { .. } => DeviceAccessClass::Cancelled,
            Self::ConsentRequired { .. } => DeviceAccessClass::ConsentRequired,
            Self::Contended { .. } => DeviceAccessClass::Contended,
            Self::Blocked { .. } => DeviceAccessClass::Blocked,
            Self::Absent { .. } => DeviceAccessClass::Absent,
            Self::Unresponsive { .. } => DeviceAccessClass::Unresponsive,
            Self::Releasing { .. } => DeviceAccessClass::Releasing,
            Self::Transport { .. } => DeviceAccessClass::Transport,
            Self::Unsupported { .. } => DeviceAccessClass::Unsupported,
        }
    }

    /// Report the provider detail this failure carried out of the call that refused.
    ///
    /// Every class names its own condition, so every variant carries a detail worth printing. A
    /// caller reads it through this accessor rather than matching the variants itself: the match
    /// lives here, where a new variant cannot compile without answering for its detail, and a
    /// downstream wildcard can never quietly drop one.
    #[must_use]
    pub fn detail(&self) -> &str {
        match self {
            Self::Cancelled { detail }
            | Self::ConsentRequired { detail }
            | Self::Contended { detail }
            | Self::Blocked { detail }
            | Self::Absent { detail }
            | Self::Unresponsive { detail }
            | Self::Releasing { detail }
            | Self::Transport { detail }
            | Self::Unsupported { detail } => detail,
        }
    }

    /// Report the [`ApplyFailureDisposition`] the kernel uses when this failure occurs during
    /// apply.
    #[must_use]
    pub(crate) fn apply_failure_disposition(&self) -> ApplyFailureDisposition {
        match self {
            Self::Cancelled { detail } => {
                ApplyFailureDisposition::Stop(DriverStopReason::Cancelled {
                    detail: detail.clone(),
                })
            },
            Self::ConsentRequired { detail } => {
                ApplyFailureDisposition::Stop(DriverStopReason::ConsentRequired {
                    detail: detail.clone(),
                })
            },
            Self::Contended { .. } => ApplyFailureDisposition::AwaitClearance(
                ClearanceWaitBound::ExemptWhileHeldElsewhere,
            ),
            // Unresponsive and Releasing both name a device that is held rather than broken: a
            // camera that opened without starting its stream, or a node Hana's own earlier open
            // still holds while it waits on the driver. The clearance re-probe answers Free once
            // that hold ends, so neither spends the device's retry budget waiting for it.
            Self::Blocked { .. } | Self::Unresponsive { .. } | Self::Releasing { .. } => {
                ApplyFailureDisposition::AwaitClearance(ClearanceWaitBound::Enforced)
            },
            Self::Absent { .. } => ApplyFailureDisposition::Reconsider,
            Self::Transport { .. } => ApplyFailureDisposition::Fault,
            Self::Unsupported { detail } => {
                ApplyFailureDisposition::Stop(DriverStopReason::Unsupported {
                    detail: detail.clone(),
                })
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::any::TypeId;

    use bevy::app::App;
    use bevy::ecs::reflect::AppTypeRegistry;
    use bevy::ecs::reflect::ReflectComponent;

    use super::ApplyFailureDisposition;
    use super::ClearanceWaitBound;
    use super::DeviceAccessClass;
    use super::DeviceAccessError;
    use super::DriverStopReason;
    use crate::DeviceAccessErrorView;

    #[test]
    fn contended_apply_failures_await_clearance() {
        assert_eq!(
            DeviceAccessError::Contended {
                detail: String::new(),
            }
            .apply_failure_disposition(),
            ApplyFailureDisposition::AwaitClearance(ClearanceWaitBound::ExemptWhileHeldElsewhere)
        );
    }

    #[test]
    fn blocked_apply_failures_await_clearance() {
        assert_eq!(
            DeviceAccessError::Blocked {
                detail: String::new(),
            }
            .apply_failure_disposition(),
            ApplyFailureDisposition::AwaitClearance(ClearanceWaitBound::Enforced)
        );
    }

    #[test]
    fn absent_apply_failures_reconsider() {
        assert_eq!(
            DeviceAccessError::Absent {
                detail: String::new(),
            }
            .apply_failure_disposition(),
            ApplyFailureDisposition::Reconsider
        );
    }

    #[test]
    fn an_unresponsive_device_awaits_clearance_without_spending_retry_budget() {
        assert_eq!(
            DeviceAccessError::Unresponsive {
                detail: String::new(),
            }
            .apply_failure_disposition(),
            ApplyFailureDisposition::AwaitClearance(ClearanceWaitBound::Enforced)
        );
    }

    #[test]
    fn a_missing_consent_stops_apply_without_a_fault() {
        assert_eq!(
            DeviceAccessError::ConsentRequired {
                detail: String::from("Choose a monitor"),
            }
            .apply_failure_disposition(),
            ApplyFailureDisposition::Stop(DriverStopReason::ConsentRequired {
                detail: String::from("Choose a monitor"),
            })
        );
    }

    #[test]
    fn a_device_this_process_is_still_releasing_awaits_clearance() {
        assert_eq!(
            DeviceAccessError::Releasing {
                detail: String::new(),
            }
            .apply_failure_disposition(),
            ApplyFailureDisposition::AwaitClearance(ClearanceWaitBound::Enforced)
        );
    }

    #[test]
    fn every_class_round_trips_through_the_error_it_builds() {
        let classes = [
            DeviceAccessClass::Cancelled,
            DeviceAccessClass::ConsentRequired,
            DeviceAccessClass::Contended,
            DeviceAccessClass::Blocked,
            DeviceAccessClass::Absent,
            DeviceAccessClass::Unresponsive,
            DeviceAccessClass::Releasing,
            DeviceAccessClass::Transport,
            DeviceAccessClass::Unsupported,
        ];

        for class in classes {
            let detail = String::from("provider detail");
            let error = DeviceAccessError::from((class, detail.clone()));

            assert_eq!(error.access_class(), class);
            assert!(format!("{error:?}").contains(&detail));
        }
    }

    #[test]
    fn every_error_reports_the_detail_its_failing_call_carried() {
        let classes = [
            DeviceAccessClass::Cancelled,
            DeviceAccessClass::ConsentRequired,
            DeviceAccessClass::Contended,
            DeviceAccessClass::Blocked,
            DeviceAccessClass::Absent,
            DeviceAccessClass::Unresponsive,
            DeviceAccessClass::Releasing,
            DeviceAccessClass::Transport,
            DeviceAccessClass::Unsupported,
        ];

        for class in classes {
            let detail = format!("{class:?} provider detail");

            assert_eq!(
                DeviceAccessError::from((class, detail.clone())).detail(),
                detail,
                "{class:?} must report its own detail, not a generic substitute"
            );
        }
    }

    #[test]
    fn device_errors_and_their_views_print_the_same_class_message() {
        let cases = [
            (
                DeviceAccessClass::Cancelled,
                "permission was cancelled or revoked",
            ),
            (DeviceAccessClass::ConsentRequired, "waiting for consent"),
            (DeviceAccessClass::Contended, "device busy"),
            (DeviceAccessClass::Blocked, "device access was refused"),
            (DeviceAccessClass::Absent, "device is unreachable"),
            (
                DeviceAccessClass::Unresponsive,
                "device opened but sent nothing",
            ),
            (
                DeviceAccessClass::Releasing,
                "Hana still holds the device from an earlier open",
            ),
            (DeviceAccessClass::Transport, "device communication failed"),
            (
                DeviceAccessClass::Unsupported,
                "this platform cannot perform the operation",
            ),
        ];

        for (class, message) in cases {
            let error = DeviceAccessError::from((class, String::from("provider detail")));
            let expected = format!("{message}: provider detail");

            assert_eq!(error.to_string(), expected, "{class:?}");
            assert_eq!(
                DeviceAccessErrorView::from(&error).to_string(),
                expected,
                "{class:?}"
            );
        }
    }

    #[test]
    fn transport_apply_failures_are_faults() {
        assert_eq!(
            DeviceAccessError::Transport {
                detail: String::new(),
            }
            .apply_failure_disposition(),
            ApplyFailureDisposition::Fault
        );
    }

    #[test]
    fn unsupported_apply_failures_stop_with_the_driver_reason() {
        let detail = String::from("the platform has no device identity contract");

        assert_eq!(
            DeviceAccessError::Unsupported {
                detail: detail.clone(),
            }
            .apply_failure_disposition(),
            ApplyFailureDisposition::Stop(DriverStopReason::Unsupported { detail })
        );
    }

    #[test]
    fn device_access_error_is_a_history_payload_not_a_component() {
        let app = App::new();
        let type_registry = app.world().resource::<AppTypeRegistry>().read();
        let type_id = TypeId::of::<DeviceAccessError>();

        assert!(type_registry.contains(type_id));
        assert!(
            type_registry
                .get_type_data::<ReflectComponent>(type_id)
                .is_none()
        );

        drop(type_registry);
    }
}

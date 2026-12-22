use std::sync::Arc;

use openlogi_core::config::Config;
use openlogi_hook::{Microphone, MicrophoneConnection, MicrophoneError, MuteState};
use openlogi_ipc::NoticeKind;

use crate::microphones::{MicrophoneMute, MicrophoneSystem, ToggleOutcome};
use crate::observable::ObservableState;
use crate::orchestrator::Orchestrator;
use crate::remembered::NoRememberedIds;

/// One connected, live microphone; `set_mute` always succeeds.
struct OneMicrophone;

impl MicrophoneSystem for OneMicrophone {
    fn list(&self) -> Vec<Microphone> {
        vec![Microphone {
            id: "mic".to_owned(),
            name: "Desk mic".to_owned(),
            connection: MicrophoneConnection::Connected {
                mute: MuteState::Live,
            },
            system_default: true,
        }]
    }

    fn set_mute(&self, _id: &str, _state: MuteState) -> Result<(), MicrophoneError> {
        Ok(())
    }
}

#[tokio::test]
async fn an_installed_microphone_service_mutes_and_posts_the_notice() {
    let observable = Arc::new(ObservableState::new("test".to_owned()));
    let mut orch = Orchestrator::new(Config::default(), Arc::clone(&observable));
    orch.set_microphone_mute(Arc::new(MicrophoneMute::new(
        Arc::new(OneMicrophone),
        Arc::new(NoRememberedIds::default()),
        Arc::clone(&observable),
    )));

    let service = orch.microphone_mute();
    let outcome = tokio::task::spawn_blocking(move || service.toggle())
        .await
        .expect("the toggle finishes");
    assert_eq!(outcome, ToggleOutcome::Muted);

    let notices = observable.notices().observe(0).await.notices;
    assert!(matches!(
        notices.as_slice(),
        [notice] if matches!(&notice.kind, NoticeKind::MicrophonesMuted { microphones } if microphones == &["Desk mic".to_owned()])
    ));
}

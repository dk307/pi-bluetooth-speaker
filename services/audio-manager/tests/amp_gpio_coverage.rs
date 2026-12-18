//! Additional integration tests for amp_gpio module to increase coverage.

use audio_manager::amp_gpio::{AmpGpio, AmpGpioConfig};

#[test]
fn amp_gpio_config_default() {
    let config = AmpGpioConfig::default();
    assert_eq!(config.enable, 14);
    assert_eq!(config.mute, 15);
    assert_eq!(config.booster, 17);
    assert_eq!(config.error, 23);
}

#[test]
fn amp_gpio_new_mocked_initial_state() {
    let (_gpio, mock) = AmpGpio::new_mocked();

    // Initial state matches open() safe orientation
    assert!(mock.mute_pin_low());
    assert!(!mock.booster_on());
    assert!(!mock.amp_awake());
    assert_eq!(mock.wake_calls(), 0);
    assert_eq!(mock.reset_calls(), 0);
    assert_eq!(mock.power_up_calls(), 0);
    assert_eq!(mock.mute_calls(), 0);
}

#[test]
fn amp_gpio_mock_wake() {
    let (gpio, mock) = AmpGpio::new_mocked();

    gpio.wake().unwrap();
    assert!(mock.amp_awake());
    assert_eq!(mock.wake_calls(), 1);

    // Idempotent
    gpio.wake().unwrap();
    assert_eq!(mock.wake_calls(), 2);
    assert!(mock.amp_awake());
}

#[test]
fn amp_gpio_mock_power_up() {
    let (gpio, mock) = AmpGpio::new_mocked();

    gpio.power_up().unwrap();
    assert!(mock.booster_on());
    assert!(mock.amp_awake());
    assert_eq!(mock.power_up_calls(), 1);
}

#[test]
fn amp_gpio_mock_reset() {
    let (gpio, mock) = AmpGpio::new_mocked();

    gpio.wake().unwrap();
    assert!(mock.amp_awake());

    gpio.reset().unwrap();
    assert!(mock.amp_awake()); // reset brings it back awake
    assert!(mock.mute_pin_low());
    assert_eq!(mock.reset_calls(), 1);
}

#[test]
fn amp_gpio_mock_reset_calls_hook() {
    let (gpio, mock) = AmpGpio::new_mocked();

    let hook_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hook_called_clone = hook_called.clone();
    mock.set_reset_hook(Some(std::sync::Arc::new(move || {
        hook_called_clone.store(true, std::sync::atomic::Ordering::SeqCst);
    })));

    gpio.reset().unwrap();
    assert!(hook_called.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn amp_gpio_mock_set_hardware_mute() {
    let (gpio, mock) = AmpGpio::new_mocked();

    assert!(mock.mute_pin_low());

    gpio.set_hardware_mute(false).unwrap();
    assert!(!mock.mute_pin_low());
    assert_eq!(mock.mute_calls(), 1);

    gpio.set_hardware_mute(true).unwrap();
    assert!(mock.mute_pin_low());
    assert_eq!(mock.mute_calls(), 2);
}

#[test]
fn amp_gpio_mock_error_active() {
    let (gpio, mock) = AmpGpio::new_mocked();

    assert!(!gpio.error_active().unwrap());

    mock.set_error_active(true);
    assert!(gpio.error_active().unwrap());

    mock.set_error_active(false);
    assert!(!gpio.error_active().unwrap());
}

#[test]
fn amp_gpio_debug_impl() {
    let (gpio, _mock) = AmpGpio::new_mocked();
    let debug_str = format!("{:?}", gpio);
    assert!(debug_str.contains("AmpGpio"));
}

#[test]
fn amp_gpio_mock_state_debug() {
    let (_gpio, mock) = AmpGpio::new_mocked();
    let debug_str = format!("{:?}", mock);
    assert!(debug_str.contains("MockGpioState"));
    assert!(debug_str.contains("awake"));
    assert!(debug_str.contains("mute_low"));
}

#[test]
fn amp_gpio_open_fails_gracefully_without_gpiochip() {
    if !std::path::Path::new("/dev/gpiochip0").exists() {
        let err = AmpGpio::open(audio_manager::amp_gpio::AmpGpioConfig::default()).unwrap_err();
        assert!(matches!(err, audio_manager::AmpError::Gpio(_)));
    }
}

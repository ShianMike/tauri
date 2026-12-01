// Copyright 2019-2024 Tauri Programme within The Commons Conservancy
// SPDX-License-Identifier: Apache-2.0
// SPDX-License-Identifier: MIT

use std::{
  collections::HashMap,
  fmt,
  sync::{Arc, Mutex},
};

use crate::{
  AppHandle, Manager, Resource, ResourceId, Runtime,
  app::GlobalTrayIconEventListener,
  image::Image,
  tray::{TrayIcon, TrayIconEvent, TrayIconId},
};

pub(crate) type TrayIconEventListener<R> = Arc<dyn Fn(&TrayIcon<R>, TrayIconEvent) + Send + Sync>;

pub struct TrayManager<R: Runtime> {
  /// icon passed in from [`tauri_utils::config::TrayIconConfig::icon_path`],
  /// used when creating tray icons from the configs.
  pub(crate) icon: Option<Image<'static>>,
  /// Tray icons
  pub(crate) icons: Mutex<Vec<(TrayIconId, ResourceId)>>,
  /// Global Tray icon event listeners.
  pub(crate) global_event_listeners: Mutex<Vec<GlobalTrayIconEventListener<AppHandle<R>>>>,
  /// Tray icon event listeners keyed by tray ID and paired with the owning tray instance ID.
  pub(crate) event_listeners: Mutex<HashMap<TrayIconId, (u64, TrayIconEventListener<R>)>>,
}

impl<R: Runtime> fmt::Debug for TrayManager<R> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("TrayManager")
      .field("icon", &self.icon)
      .finish()
  }
}

impl<R: Runtime> TrayManager<R> {
  pub fn on_tray_icon_event<F: Fn(&AppHandle<R>, TrayIconEvent) + Send + Sync + 'static>(
    &self,
    handler: F,
  ) {
    self
      .global_event_listeners
      .lock()
      .unwrap()
      .push(Box::new(handler));
  }

  pub fn tray_by_id<'a, I>(&self, app: &AppHandle<R>, id: &'a I) -> Option<TrayIcon<R>>
  where
    I: ?Sized,
    TrayIconId: PartialEq<&'a I>,
  {
    let icons = self.icons.lock().unwrap();
    icons.iter().find_map(|(tray_icon_id, rid)| {
      if tray_icon_id == &id {
        let icon = app.resources_table().get::<TrayIcon<R>>(*rid).ok()?;
        Some(Arc::unwrap_or_clone(icon))
      } else {
        None
      }
    })
  }

  pub fn tray_resource_by_id<'a, I>(&self, id: &'a I) -> Option<ResourceId>
  where
    I: ?Sized,
    TrayIconId: PartialEq<&'a I>,
  {
    let icons = self.icons.lock().unwrap();
    icons.iter().find_map(|(tray_icon_id, rid)| {
      if tray_icon_id == &id {
        Some(*rid)
      } else {
        None
      }
    })
  }

  pub fn remove_tray_by_id<'a, I>(&self, app: &AppHandle<R>, id: &'a I) -> Option<TrayIcon<R>>
  where
    I: ?Sized,
    TrayIconId: PartialEq<&'a I>,
  {
    let rid = self.tray_resource_by_id(id)?;
    let icon = app.resources_table().take::<TrayIcon<R>>(rid).ok()?;
    let icon_to_return = icon.clone();
    icon.close();
    Some(Arc::unwrap_or_clone(icon_to_return))
  }

  pub(crate) fn set_event_listener(
    &self,
    id: TrayIconId,
    instance_id: u64,
    listener: TrayIconEventListener<R>,
  ) {
    let prev = {
      self
        .event_listeners
        .lock()
        .unwrap()
        .insert(id, (instance_id, listener))
    };
    drop(prev);
  }

  pub(crate) fn get_event_listener(&self, id: &TrayIconId) -> Option<TrayIconEventListener<R>> {
    self
      .event_listeners
      .lock()
      .unwrap()
      .get(id)
      .map(|(_, listener)| Arc::clone(listener))
  }

  pub(crate) fn remove_event_listener(&self, id: &TrayIconId, instance_id: u64) {
    let removed = {
      let mut listeners = self.event_listeners.lock().unwrap();
      if listeners
        .get(id)
        .is_some_and(|(stored_id, _)| *stored_id == instance_id)
      {
        listeners.remove(id)
      } else {
        None
      }
    };
    drop(removed);
  }
}

#[cfg(test)]
mod tests {
  use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
  };

  use super::*;
  use crate::test::MockRuntime;

  struct DropCounter(Arc<AtomicUsize>);

  impl Drop for DropCounter {
    fn drop(&mut self) {
      self.0.fetch_add(1, Ordering::SeqCst);
    }
  }

  #[test]
  fn event_listener_instance_cleanup_and_replacement() {
    let app = crate::test::mock_app();
    let tray_manager = &app.handle().manager.tray;
    let id = TrayIconId::new("tray-1");

    let dropped_first = Arc::new(AtomicUsize::new(0));
    let guard_first = DropCounter(dropped_first.clone());
    tray_manager.set_event_listener(
      id.clone(),
      1,
      Arc::new(move |_tray: &TrayIcon<MockRuntime>, _event| {
        let _keep = &guard_first;
      }),
    );

    // Replacing with a new instance ID drops the previous listener immediately.
    let dropped_second = Arc::new(AtomicUsize::new(0));
    let guard_second = DropCounter(dropped_second.clone());
    tray_manager.set_event_listener(
      id.clone(),
      2,
      Arc::new(move |_tray: &TrayIcon<MockRuntime>, _event| {
        let _keep = &guard_second;
      }),
    );
    assert_eq!(dropped_first.load(Ordering::SeqCst), 1);
    assert_eq!(dropped_second.load(Ordering::SeqCst), 0);

    // Dropping the stale instance ID must not remove the replacement listener.
    tray_manager.remove_event_listener(&id, 1);
    assert!(tray_manager.get_event_listener(&id).is_some());
    assert_eq!(dropped_second.load(Ordering::SeqCst), 0);

    // Dropping the active instance ID removes and drops its listener.
    tray_manager.remove_event_listener(&id, 2);
    assert!(tray_manager.get_event_listener(&id).is_none());
    assert_eq!(dropped_second.load(Ordering::SeqCst), 1);
  }

  #[test]
  fn removing_listener_during_drop_or_dispatch_does_not_deadlock() {
    let app = crate::test::mock_app();
    let id = TrayIconId::new("reentrant");

    // Re-entrant drop: dropping listener #1 triggers remove_event_listener for #2.
    let inner_dropped = Arc::new(AtomicUsize::new(0));
    struct ReentrantGuard {
      app_handle: AppHandle<MockRuntime>,
      other_id: TrayIconId,
      counter: Arc<AtomicUsize>,
    }
    impl Drop for ReentrantGuard {
      fn drop(&mut self) {
        self
          .app_handle
          .manager
          .tray
          .remove_event_listener(&self.other_id, 99);
        self.counter.fetch_add(1, Ordering::SeqCst);
      }
    }

    let other_id = TrayIconId::new("other");
    let handle = app.handle();
    handle.manager.tray.set_event_listener(
      other_id.clone(),
      99,
      Arc::new(|_tray: &TrayIcon<MockRuntime>, _event| {}),
    );
    let guard = ReentrantGuard {
      app_handle: handle.clone(),
      other_id: other_id.clone(),
      counter: inner_dropped.clone(),
    };
    handle.manager.tray.set_event_listener(
      id.clone(),
      10,
      Arc::new(move |_tray: &TrayIcon<MockRuntime>, _event| {
        let _keep = &guard;
      }),
    );

    // Simulate cloning out for dispatch, then removing while listener is held.
    let cloned = handle.manager.tray.get_event_listener(&id).unwrap();
    handle.manager.tray.remove_event_listener(&id, 10);
    assert!(handle.manager.tray.get_event_listener(&id).is_none());
    drop(cloned);

    assert_eq!(inner_dropped.load(Ordering::SeqCst), 1);
    assert!(handle.manager.tray.get_event_listener(&other_id).is_none());
  }
}

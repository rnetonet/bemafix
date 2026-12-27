//! Reinício do serviço Spooler de Impressão.

use std::{
    thread::sleep,
    time::{Duration, Instant},
};

use windows::{
    Win32::{Foundation::ERROR_TIMEOUT, System::Services::*},
    core::{Error, HSTRING, Owned, PCWSTR, Result},
};

use crate::win32::read_buffer;

const TIMEOUT: Duration = Duration::from_secs(30);

pub fn ensure_running() -> Result<()> {
    let manager = manager()?;
    let spooler = open(&manager, &HSTRING::from("Spooler"))?;
    start(&spooler)
}

/// Para e inicia o spooler, junto com os serviços que dependem dele (como o Fax).
pub fn restart() -> Result<()> {
    let manager = manager()?;
    let spooler = open(&manager, &HSTRING::from("Spooler"))?;
    let dependents = active_dependents(&spooler)?;

    let stopped = dependents
        .iter()
        .try_for_each(|name| stop(&open(&manager, name)?))
        .and_then(|()| stop(&spooler));

    // Mesmo que a parada falhe, nunca deixar o computador sem spooler.
    let started = start(&spooler);
    for name in dependents.iter().rev() {
        let _ = open(&manager, name).and_then(|service| start(&service));
    }
    stopped.and(started)
}

type Service = Owned<SC_HANDLE>;

fn manager() -> Result<Service> {
    unsafe {
        OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT)
            .map(|handle| Owned::new(handle))
    }
}

fn open(manager: &Service, name: &HSTRING) -> Result<Service> {
    let access = SERVICE_QUERY_STATUS | SERVICE_START | SERVICE_STOP | SERVICE_ENUMERATE_DEPENDENTS;
    unsafe { OpenServiceW(**manager, name, access).map(|handle| Owned::new(handle)) }
}

fn state(service: &Service) -> Result<SERVICE_STATUS_CURRENT_STATE> {
    let mut status = SERVICE_STATUS::default();
    unsafe { QueryServiceStatus(**service, &mut status)? };
    Ok(status.dwCurrentState)
}

fn stop(service: &Service) -> Result<()> {
    match state(service)? {
        SERVICE_STOPPED => return Ok(()),
        SERVICE_STOP_PENDING => {}
        _ => {
            let mut status = SERVICE_STATUS::default();
            unsafe { ControlService(**service, SERVICE_CONTROL_STOP, &mut status)? };
        }
    }
    wait_for(service, SERVICE_STOPPED)
}

fn start(service: &Service) -> Result<()> {
    // Uma parada ainda em andamento precisa terminar antes do início.
    if state(service)? == SERVICE_STOP_PENDING {
        wait_for(service, SERVICE_STOPPED)?;
    }
    if state(service)? == SERVICE_STOPPED {
        unsafe { StartServiceW(**service, None)? };
    }
    wait_for(service, SERVICE_RUNNING)
}

fn wait_for(service: &Service, wanted: SERVICE_STATUS_CURRENT_STATE) -> Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    while state(service)? != wanted {
        if Instant::now() >= deadline {
            return Err(Error::new(
                ERROR_TIMEOUT.to_hresult(),
                "o serviço não respondeu em 30 segundos",
            ));
        }
        sleep(Duration::from_millis(200));
    }
    Ok(())
}

fn active_dependents(service: &Service) -> Result<Vec<HSTRING>> {
    let (buffer, count) = read_buffer(|buffer, needed, count| unsafe {
        let size = buffer.as_ref().map_or(0, |bytes| bytes.len() as u32);
        let entries = buffer.map(|bytes| bytes.as_mut_ptr().cast());
        EnumDependentServicesW(**service, SERVICE_ACTIVE, entries, size, needed, count)
    })?;
    // SAFETY: o Windows escreveu `count` registros no início do buffer alinhado, e os textos
    // apontam para dentro dele.
    unsafe {
        std::slice::from_raw_parts(buffer.as_ptr().cast::<ENUM_SERVICE_STATUSW>(), count)
            .iter()
            .map(|entry| Ok(HSTRING::from(entry.lpServiceName.to_string()?)))
            .collect()
    }
}

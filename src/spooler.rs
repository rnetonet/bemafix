//! Acesso ao spooler: impressoras, filas e portas.

use windows::{
    Win32::{
        Foundation::{ERROR_UNKNOWN_PORT, HANDLE, WIN32_ERROR},
        Graphics::Printing::*,
    },
    core::{Error, HSTRING, PCWSTR, PWSTR, Result, w},
};

use crate::{bematech::is_bematech_name, win32::read_buffer};

#[derive(Debug)]
pub struct Printer {
    pub name: String,
    pub driver: String,
    /// Porta como o spooler a grava, por exemplo `COM3:` ou `USB001`.
    pub port: String,
    pub jobs: u32,
    pub paused: bool,
    pub offline: bool,
}

impl Printer {
    pub fn is_bematech(&self) -> bool {
        is_bematech_name(&self.name) || is_bematech_name(&self.driver)
    }
}

/// Forma canônica do nome da porta: `com3:` e `COM3` são a mesma porta.
pub fn normalize_port(port: &str) -> String {
    port.trim().trim_end_matches(':').to_uppercase()
}

/// Impressoras locais. Compartilhadas por outro computador ficam de fora: a porta é de lá.
pub fn printers() -> Result<Vec<Printer>> {
    let (buffer, count) = read_buffer(|buffer, needed, count| unsafe {
        EnumPrintersW(PRINTER_ENUM_LOCAL, PCWSTR::null(), 2, buffer, needed, count)
    })?;
    // SAFETY: o spooler escreveu `count` registros no início do buffer, alinhado a 8 bytes, e os
    // textos apontam para dentro dele.
    let infos =
        unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<PRINTER_INFO_2W>(), count) };
    Ok(infos
        .iter()
        .map(|info| Printer {
            name: text(info.pPrinterName),
            driver: text(info.pDriverName),
            port: text(info.pPortName),
            jobs: info.cJobs,
            paused: info.Status & PRINTER_STATUS_PAUSED != 0,
            offline: info.Attributes & PRINTER_ATTRIBUTE_WORK_OFFLINE != 0,
        })
        .collect())
}

/// Cancela todos os trabalhos da fila.
pub fn purge(printer: &str) -> Result<()> {
    let handle = PrinterHandle::open(&HSTRING::from(printer), PRINTER_ACCESS_ADMINISTER)?;
    unsafe { SetPrinterW(handle.0, 0, None, PRINTER_CONTROL_PURGE) }
}

/// Aponta a impressora para `port` (nome normalizado), registrando a porta se preciso.
pub fn set_port(printer: &str, port: &str) -> Result<()> {
    let registered = match find_port(port)? {
        Some(name) => name,
        None => {
            add_local_port(port)?;
            format!("{port}:")
        }
    };

    let handle = PrinterHandle::open(&HSTRING::from(printer), PRINTER_ALL_ACCESS)?;
    let (mut buffer, _) =
        read_buffer(|buffer, needed, _| unsafe { GetPrinterW(handle.0, 2, buffer, needed) })?;
    let port_name = HSTRING::from(&registered);
    // SAFETY: GetPrinterW nível 2 preencheu o buffer alinhado com um PRINTER_INFO_2W, e
    // `port_name` vive até depois do SetPrinterW.
    unsafe {
        let info = &mut *buffer.as_mut_ptr().cast::<PRINTER_INFO_2W>();
        info.pPortName = PWSTR(port_name.as_ptr().cast_mut());
        // Nulo significa "manter o descritor de segurança atual".
        info.pSecurityDescriptor = Default::default();
        SetPrinterW(handle.0, 2, Some(buffer.as_ptr().cast()), 0)
    }
}

fn find_port(port: &str) -> Result<Option<String>> {
    let (buffer, count) = read_buffer(|buffer, needed, count| unsafe {
        EnumPortsW(PCWSTR::null(), 1, buffer, needed, count).ok()
    })?;
    // SAFETY: como em `printers`.
    let infos =
        unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<PORT_INFO_1W>(), count) };
    Ok(infos
        .iter()
        .map(|info| text(info.pName))
        .find(|name| normalize_port(name) == port))
}

/// Cria uma porta local COM. Portas USB são criadas pelo próprio Windows.
fn add_local_port(port: &str) -> Result<()> {
    if !port.starts_with("COM") {
        return Err(Error::new(
            ERROR_UNKNOWN_PORT.to_hresult(),
            format!("a porta {port} não está registrada no spooler"),
        ));
    }
    let monitor = PrinterHandle::open(
        &HSTRING::from(",XcvMonitor Local Port"),
        SERVER_ACCESS_ADMINISTER,
    )?;
    let name: Vec<u8> = format!("{port}:\0")
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    let (mut needed, mut status) = (0, 0);
    unsafe {
        XcvDataW(
            HANDLE(monitor.0.Value),
            w!("AddPort"),
            Some(&name),
            None,
            &mut needed,
            Some(&mut status),
        )
    }
    .ok()?;
    WIN32_ERROR(status).ok()
}

struct PrinterHandle(PRINTER_HANDLE);

impl PrinterHandle {
    fn open(name: &HSTRING, access: PRINTER_ACCESS_RIGHTS) -> Result<Self> {
        let defaults = PRINTER_DEFAULTSW {
            DesiredAccess: access,
            ..Default::default()
        };
        let mut handle = PRINTER_HANDLE::default();
        unsafe { OpenPrinterW(name, &mut handle, Some(&defaults))? };
        Ok(Self(handle))
    }
}

impl Drop for PrinterHandle {
    fn drop(&mut self) {
        let _ = unsafe { ClosePrinter(self.0) };
    }
}

fn text(value: PWSTR) -> String {
    if value.is_null() {
        String::new()
    } else {
        unsafe { value.to_string() }.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_names_are_normalized() {
        assert_eq!(normalize_port("com3:"), "COM3");
        assert_eq!(normalize_port("USB001"), "USB001");
    }

    #[test]
    fn lists_real_printers_and_ports() {
        printers().expect("listar impressoras");
        assert_eq!(find_port("LPT1").unwrap().as_deref(), Some("LPT1:"));
    }
}

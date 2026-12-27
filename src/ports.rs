//! Descoberta das portas físicas e verificação do que está ligado nelas.

use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    thread,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Devices::{Communication::*, DeviceAndDriverInstallation::*},
        Foundation::{
            ERROR_ACCESS_DENIED, ERROR_BUSY, ERROR_DEVICE_NOT_CONNECTED, ERROR_FILE_NOT_FOUND,
            ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, ERROR_PATH_NOT_FOUND,
            ERROR_SHARING_VIOLATION, HANDLE, WIN32_ERROR,
        },
        Graphics::Printing::{GUID_DEVINTERFACE_USBPRINT, IOCTL_USBPRINT_GET_1284_ID},
        Storage::FileSystem::{FILE_FLAG_OVERLAPPED, ReadFile, WriteFile},
        System::{
            IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED},
            Threading::{CreateEventW, WaitForSingleObject},
        },
    },
    core::{GUID, Owned, PCWSTR},
};
use windows_registry::LOCAL_MACHINE;

use crate::{
    bematech::{is_bematech_name, is_bematech_usb},
    protocol::{self, Reply, Transport},
    spooler::normalize_port,
};

const IOCTL_PAR_QUERY_INFORMATION: u32 = 0x0016_0004;
const BAUD_RATES: [u32; 5] = [115_200, 9_600, 19_200, 38_400, 57_600];
const TCP_MONITOR: &str =
    r"SYSTEM\CurrentControlSet\Control\Print\Monitors\Standard TCP/IP Port\Ports";

#[derive(Debug)]
pub enum Link {
    Serial,
    /// COM virtual de Bluetooth: abrir pode travar por muitos segundos.
    Bluetooth,
    Parallel,
    /// Classe de impressora USB, com o caminho do dispositivo.
    Usb {
        path: String,
    },
    Network {
        address: String,
    },
}

/// Porta com um dispositivo presente no Windows.
#[derive(Debug)]
pub struct Port {
    pub name: String,
    pub label: String,
    /// O identificador USB é da Bematech.
    pub bematech_usb: bool,
    pub link: Link,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reading {
    /// Impressora Bematech respondeu.
    Bematech {
        model: String,
        warnings: Vec<String>,
    },
    /// Algo respondeu, sem se identificar como Bematech.
    Unidentified,
    /// Há outra impressora nesta porta.
    Other(String),
    Silent,
    /// A porta não existe ou não há nada ligado nela.
    Absent,
    /// Outro programa está usando a porta.
    Busy,
    Unknown(String),
}

/// Portas COM, LPT e USB de impressora presentes agora.
pub fn discover() -> windows::core::Result<Vec<Port>> {
    let mut ports = serial_and_parallel()?;
    ports.extend(usb_printers()?);
    Ok(ports)
}

/// Verifica a porta em que uma fila está configurada.
pub fn check_named(name: &str, present: &[Port]) -> Reading {
    let name = normalize_port(name);
    if let Some(port) = present.iter().find(|port| port.name == name) {
        return check(port);
    }
    if let Some(address) = network_address(&name) {
        return check(&Port {
            label: address.clone(),
            name,
            bematech_usb: false,
            link: Link::Network { address },
        });
    }
    let is_physical = ["COM", "LPT", "USB"].iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
    });
    if is_physical {
        Reading::Absent
    } else {
        Reading::Unknown("tipo de porta sem suporte a verificação".into())
    }
}

pub fn check(port: &Port) -> Reading {
    let result = match &port.link {
        Link::Serial => check_serial(port),
        Link::Usb { path } => check_usb(port, path),
        Link::Parallel => check_parallel(port),
        Link::Network { address } => check_network(port, address),
        Link::Bluetooth => return Reading::Unknown("porta Bluetooth não é verificada".into()),
    };
    result.unwrap_or_else(|error| match win32_code(&error) {
        Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_DEVICE_NOT_CONNECTED) => {
            Reading::Absent
        }
        Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_BUSY) => Reading::Busy,
        _ => Reading::Unknown(error.to_string()),
    })
}

/// Verifica várias portas ao mesmo tempo e entrega os resultados na ordem recebida.
/// Quase todo o tempo é espera por resposta, então cada porta tem sua própria thread.
pub fn check_all<'a>(ports: &[&'a Port], mut on_checked: impl FnMut(&'a Port, Reading)) {
    thread::scope(|scope| {
        let checks: Vec<_> = ports
            .iter()
            .map(|&port| (port, scope.spawn(move || check(port))))
            .collect();
        for (port, reading) in checks {
            on_checked(port, reading.join().expect("a verificação da porta falhou"));
        }
    });
}

fn reading_from(reply: Reply, port: &Port) -> Reading {
    match reply {
        Reply::Bematech { warnings } => Reading::Bematech {
            model: port.label.clone(),
            warnings,
        },
        // O fabricante já é conhecido pelo USB, então qualquer resposta basta.
        Reply::Unidentified if port.bematech_usb => Reading::Bematech {
            model: port.label.clone(),
            warnings: vec![],
        },
        Reply::Unidentified => Reading::Unidentified,
        Reply::None => Reading::Silent,
    }
}

// ---------------------------------------------------------------- serial

fn check_serial(port: &Port) -> io::Result<Reading> {
    let mut serial = Serial::open(&port.name)?;
    let configured = configured_baud(&port.name);
    let mut rates: Vec<u32> = configured
        .into_iter()
        .chain(
            BAUD_RATES
                .into_iter()
                .filter(|rate| Some(*rate) != configured),
        )
        .collect();
    // Em COM virtual USB a velocidade não importa; na serial real é preciso procurá-la.
    if port.bematech_usb {
        rates.truncate(1);
    }

    let mut best = Reading::Silent;
    for rate in rates {
        serial.set_baud(rate)?;
        let mut reading = reading_from(protocol::query(&mut serial, port.bematech_usb)?, port);
        if let Reading::Bematech { warnings, .. } = &mut reading {
            if let Some(configured) = configured.filter(|configured| *configured != rate) {
                warnings.push(format!(
                    "a impressora usa {rate} bps, mas a porta está configurada para {configured} bps"
                ));
            }
            return Ok(reading);
        }
        if reading == Reading::Unidentified {
            best = reading;
        }
    }
    Ok(best)
}

/// Velocidade que o spooler usa na porta, gravada como `9600,n,8,1`.
fn configured_baud(port: &str) -> Option<u32> {
    LOCAL_MACHINE
        .open(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Ports")
        .and_then(|key| key.get_string(format!("{port}:")))
        .ok()?
        .split(',')
        .next()?
        .trim()
        .parse()
        .ok()
}

/// Porta serial aberta; devolve a configuração original ao fechar.
struct Serial {
    file: File,
    original: DCB,
}

impl Serial {
    fn open(name: &str) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(format!(r"\\.\{name}"))?;
        let mut original = DCB {
            DCBlength: size_of::<DCB>() as u32,
            ..Default::default()
        };
        unsafe { GetCommState(handle(&file), &mut original) }.map_err(os_error)?;
        Ok(Self { file, original })
    }

    fn set_baud(&mut self, rate: u32) -> io::Result<()> {
        // fBinary, DTR e RTS ligados, sem controle de fluxo (senão o envio poderia travar).
        const FLAGS: u32 = 1 | (1 << 4) | (1 << 12);
        let dcb = DCB {
            BaudRate: rate,
            ByteSize: 8,
            Parity: NOPARITY,
            StopBits: ONESTOPBIT,
            _bitfield: FLAGS,
            ..self.original
        };
        unsafe { SetCommState(handle(&self.file), &dcb) }.map_err(os_error)
    }
}

impl Drop for Serial {
    fn drop(&mut self) {
        let _ = unsafe { SetCommState(handle(&self.file), &self.original) };
    }
}

impl Transport for Serial {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        // Descarta restos de respostas anteriores.
        unsafe { PurgeComm(handle(&self.file), PURGE_RXCLEAR | PURGE_TXCLEAR) }
            .map_err(os_error)?;
        let timeouts = COMMTIMEOUTS {
            WriteTotalTimeoutConstant: 500,
            ..Default::default()
        };
        unsafe { SetCommTimeouts(handle(&self.file), &timeouts) }.map_err(os_error)?;
        match self.file.write(bytes) {
            Ok(_) => Ok(()),
            // Nada saiu no prazo: trata como aparelho mudo.
            Err(error) if error.kind() == io::ErrorKind::TimedOut => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn receive(&mut self, max: usize, timeout: Duration) -> io::Result<Vec<u8>> {
        let timeouts = COMMTIMEOUTS {
            ReadTotalTimeoutConstant: timeout.as_millis() as u32,
            ..Default::default()
        };
        unsafe { SetCommTimeouts(handle(&self.file), &timeouts) }.map_err(os_error)?;
        let mut buffer = vec![0; max];
        let count = self.file.read(&mut buffer)?;
        buffer.truncate(count);
        Ok(buffer)
    }
}

// ---------------------------------------------------------------- USB

fn check_usb(port: &Port, path: &str) -> io::Result<Reading> {
    let mut usb = Usb::open(path)?;
    // Pedido direto ao dispositivo: ter resposta já prova que ele está ligado.
    let id = usb.device_id().ok();
    let model = id
        .as_deref()
        .and_then(model_from_1284)
        .unwrap_or_else(|| port.label.clone());
    if !port.bematech_usb && !is_bematech_name(&model) {
        return Ok(match id {
            Some(_) => Reading::Other(model),
            None => Reading::Silent,
        });
    }
    let warnings = match protocol::query(&mut usb, true) {
        Ok(Reply::Bematech { warnings }) => warnings,
        Ok(Reply::Unidentified) => vec![],
        Ok(Reply::None) | Err(_) if id.is_some() => {
            vec!["ligada, mas não informou o status".to_string()]
        }
        Ok(Reply::None) => return Ok(Reading::Silent),
        Err(error) => return Err(error),
    };
    Ok(Reading::Bematech { model, warnings })
}

/// Extrai "fabricante modelo" de um texto como `MFG:Bematech;MDL:MP-4200 TH;`.
fn model_from_1284(id: &str) -> Option<String> {
    let field = |names: [&str; 2]| {
        id.split(';').find_map(|pair| {
            let (key, value) = pair.split_once(':')?;
            names
                .contains(&key.trim().to_uppercase().as_str())
                .then(|| value.trim().to_string())
        })
    };
    let maker = field(["MFG", "MANUFACTURER"]).unwrap_or_default();
    let model = field(["MDL", "MODEL"])?;
    Some(format!("{maker} {model}").trim().to_string())
}

/// Dispositivo usbprint em modo assíncrono, para que toda operação tenha prazo.
struct Usb {
    event: Owned<HANDLE>,
    file: File,
}

impl Usb {
    fn open(path: &str) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_OVERLAPPED.0)
            .open(path)?;
        let event = unsafe {
            CreateEventW(None, true, false, PCWSTR::null()).map(|event| Owned::new(event))
        }
        .map_err(os_error)?;
        Ok(Self { event, file })
    }

    fn device_id(&mut self) -> io::Result<String> {
        let mut buffer = [0u8; 1024];
        let device = handle(&self.file);
        let count = self.run(Duration::from_secs(2), |overlapped| unsafe {
            DeviceIoControl(
                device,
                IOCTL_USBPRINT_GET_1284_ID,
                None,
                0,
                Some(buffer.as_mut_ptr().cast()),
                buffer.len() as u32,
                None,
                Some(overlapped),
            )
        })?;
        // Os dois primeiros bytes são o tamanho.
        let text = buffer.get(2..count).unwrap_or_default();
        Ok(String::from_utf8_lossy(text)
            .trim_end_matches('\0')
            .to_string())
    }

    /// Executa uma operação e a cancela se passar do prazo; devolve os bytes transferidos.
    fn run(
        &self,
        timeout: Duration,
        operation: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
    ) -> io::Result<usize> {
        let mut overlapped = OVERLAPPED {
            hEvent: *self.event,
            ..Default::default()
        };
        let overlapped = &raw mut overlapped;
        if let Err(error) = operation(overlapped)
            && error.code() != ERROR_IO_PENDING.to_hresult()
        {
            return Err(os_error(error));
        }
        let mut count = 0;
        unsafe {
            WaitForSingleObject(*self.event, timeout.as_millis() as u32);
            // Sem efeito se já terminou. A espera abaixo garante que o driver largou o buffer.
            let _ = CancelIoEx(handle(&self.file), Some(overlapped));
            GetOverlappedResult(handle(&self.file), overlapped, &mut count, true)
        }
        .map_err(os_error)?;
        Ok(count as usize)
    }
}

impl Transport for Usb {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        let device = handle(&self.file);
        self.run(Duration::from_secs(1), |overlapped| unsafe {
            WriteFile(device, Some(bytes), None, Some(overlapped))
        })?;
        Ok(())
    }

    fn receive(&mut self, max: usize, timeout: Duration) -> io::Result<Vec<u8>> {
        let device = handle(&self.file);
        let deadline = Instant::now() + timeout;
        let mut received = Vec::new();
        while received.len() < max {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let mut buffer = [0u8; 64];
            let read = self.run(left, |overlapped| unsafe {
                ReadFile(device, Some(&mut buffer), None, Some(overlapped))
            });
            match read {
                // A impressora pode devolver pacotes vazios enquanto prepara a resposta.
                Ok(0) => thread::sleep(Duration::from_millis(20)),
                Ok(count) => received.extend(&buffer[..count]),
                // O prazo acabou e `run` cancelou a leitura.
                Err(error) if win32_code(&error) == Some(ERROR_OPERATION_ABORTED) => break,
                Err(error) => return Err(error),
            }
        }
        received.truncate(max);
        Ok(received)
    }
}

// ---------------------------------------------------------------- paralela

/// A LPT só informa sinais elétricos: dá para saber se há algo ligado, não qual aparelho é.
fn check_parallel(port: &Port) -> io::Result<Reading> {
    const POWER_OFF: u8 = 0x10;
    const NOT_CONNECTED: u8 = 0x20;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(format!(r"\\.\{}", port.name))?;
    let mut status = 0u8;
    let mut count = 0;
    unsafe {
        DeviceIoControl(
            handle(&file),
            IOCTL_PAR_QUERY_INFORMATION,
            None,
            0,
            Some((&raw mut status).cast()),
            1,
            Some(&mut count),
            None,
        )
    }
    .map_err(os_error)?;
    Ok(if status & (POWER_OFF | NOT_CONNECTED) != 0 {
        Reading::Absent
    } else {
        Reading::Unidentified
    })
}

// ---------------------------------------------------------------- rede

/// Endereço de uma porta "Standard TCP/IP" do Windows.
fn network_address(port: &str) -> Option<String> {
    let key = LOCAL_MACHINE.open(TCP_MONITOR).ok()?;
    let name = key.keys().ok()?.find(|name| normalize_port(name) == port)?;
    let key = key.open(name).ok()?;
    let host = ["HostName", "IPAddress"]
        .into_iter()
        .filter_map(|value| key.get_string(value).ok())
        .find(|host| !host.is_empty())?;
    Some(format!(
        "{host}:{}",
        key.get_u32("PortNumber").unwrap_or(9100)
    ))
}

fn check_network(port: &Port, address: &str) -> io::Result<Reading> {
    let Ok(Some(address)) = address.to_socket_addrs().map(|mut found| found.next()) else {
        return Ok(Reading::Absent);
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_secs(3)) else {
        return Ok(Reading::Absent);
    };
    Ok(reading_from(
        protocol::query(&mut stream, port.bematech_usb)?,
        port,
    ))
}

impl Transport for TcpStream {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.set_write_timeout(Some(Duration::from_secs(1)))?;
        self.write_all(bytes)
    }

    fn receive(&mut self, max: usize, timeout: Duration) -> io::Result<Vec<u8>> {
        let deadline = Instant::now() + timeout;
        let mut received = Vec::new();
        while received.len() < max {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            self.set_read_timeout(Some(left))?;
            let mut buffer = vec![0; max - received.len()];
            match self.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => received.extend(&buffer[..count]),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(received)
    }
}

// ---------------------------------------------------------------- descoberta

type DeviceList = Owned<HDEVINFO>;

fn present_devices(
    class: &GUID,
    flags: SETUP_DI_GET_CLASS_DEVS_FLAGS,
) -> windows::core::Result<DeviceList> {
    unsafe {
        SetupDiGetClassDevsW(Some(class), PCWSTR::null(), None, DIGCF_PRESENT | flags)
            .map(|list| Owned::new(list))
    }
}

fn device_info() -> SP_DEVINFO_DATA {
    SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    }
}

fn serial_and_parallel() -> windows::core::Result<Vec<Port>> {
    let list = present_devices(&GUID_DEVCLASS_PORTS, Default::default())?;
    let mut ports = Vec::new();
    for index in 0.. {
        let mut device = device_info();
        if unsafe { SetupDiEnumDeviceInfo(*list, index, &mut device) }.is_err() {
            break;
        }
        let mut id = [0u16; 512];
        if unsafe { SetupDiGetDeviceInstanceIdW(*list, &device, Some(&mut id), None) }.is_err() {
            continue;
        }
        let id = until_nul(&String::from_utf16_lossy(&id)).to_uppercase();
        let Ok(name) = LOCAL_MACHINE
            .open(format!(
                r"SYSTEM\CurrentControlSet\Enum\{id}\Device Parameters"
            ))
            .and_then(|key| key.get_string("PortName"))
        else {
            continue;
        };
        let name = normalize_port(&name);
        let link = if name.starts_with("LPT") {
            Link::Parallel
        } else if id.starts_with("BTH") {
            Link::Bluetooth
        } else {
            Link::Serial
        };
        let label = device_property(&list, &device, SPDRP_FRIENDLYNAME)
            .or_else(|| device_property(&list, &device, SPDRP_DEVICEDESC))
            .unwrap_or_else(|| name.clone());
        ports.push(Port {
            bematech_usb: is_bematech_usb(&id),
            name,
            label,
            link,
        });
    }
    Ok(ports)
}

fn usb_printers() -> windows::core::Result<Vec<Port>> {
    let list = present_devices(&GUID_DEVINTERFACE_USBPRINT, DIGCF_DEVICEINTERFACE)?;
    let mut ports = Vec::new();
    for index in 0.. {
        let mut interface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        let found = unsafe {
            SetupDiEnumDeviceInterfaces(
                *list,
                None,
                &GUID_DEVINTERFACE_USBPRINT,
                index,
                &mut interface,
            )
        };
        if found.is_err() {
            break;
        }
        let Some((path, device)) = interface_path(&list, &interface) else {
            continue;
        };
        let Some(name) = usb_port_name(&path) else {
            continue;
        };
        ports.push(Port {
            label: device_property(&list, &device, SPDRP_DEVICEDESC).unwrap_or_default(),
            bematech_usb: is_bematech_usb(&path),
            name,
            link: Link::Usb { path },
        });
    }
    Ok(ports)
}

fn interface_path(
    list: &DeviceList,
    interface: &SP_DEVICE_INTERFACE_DATA,
) -> Option<(String, SP_DEVINFO_DATA)> {
    let mut buffer = [0u64; 256];
    let mut device = device_info();
    let detail = buffer
        .as_mut_ptr()
        .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
    // SAFETY: o buffer é alinhado e seu tamanho real é informado; o caminho termina em zero.
    unsafe {
        (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        SetupDiGetDeviceInterfaceDetailW(
            **list,
            interface,
            Some(detail),
            size_of_val(&buffer) as u32,
            None,
            Some(&mut device),
        )
        .ok()?;
        let path = PCWSTR((&raw const (*detail).DevicePath).cast())
            .to_string()
            .ok()?;
        Some((path, device))
    }
}

/// Nome `USB001` que o Windows associou a uma impressora USB.
fn usb_port_name(path: &str) -> Option<String> {
    let key = LOCAL_MACHINE
        .open(format!(
            r"SYSTEM\CurrentControlSet\Control\DeviceClasses\{{{GUID_DEVINTERFACE_USBPRINT:?}}}\{}\#\Device Parameters",
            path.replace('\\', "#")
        ))
        .ok()?;
    let base = key.get_string("Base Name").unwrap_or_else(|_| "USB".into());
    Some(format!("{base}{:03}", key.get_u32("Port Number").ok()?).to_uppercase())
}

fn device_property(
    list: &DeviceList,
    device: &SP_DEVINFO_DATA,
    property: SETUP_DI_REGISTRY_PROPERTY,
) -> Option<String> {
    let mut buffer = [0u8; 1024];
    unsafe {
        SetupDiGetDeviceRegistryPropertyW(**list, device, property, None, Some(&mut buffer), None)
    }
    .ok()?;
    let text = String::from_utf16le_lossy(&buffer);
    Some(until_nul(&text).to_string()).filter(|text| !text.is_empty())
}

fn until_nul(text: &str) -> &str {
    text.split('\0').next().unwrap_or_default()
}

fn handle(file: &File) -> HANDLE {
    HANDLE(file.as_raw_handle())
}

fn win32_code(error: &io::Error) -> Option<WIN32_ERROR> {
    error.raw_os_error().map(|code| WIN32_ERROR(code as u32))
}

/// Preserva o código Win32, que `check` usa para classificar a falha.
fn os_error(error: windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error(error.code().0 & 0xFFFF)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn reads_model_from_1284_id() {
        assert_eq!(
            model_from_1284("MFG:Bematech;CMD:ESC;MDL:MP-4200 TH;CLS:PRINTER;").as_deref(),
            Some("Bematech MP-4200 TH")
        );
        assert_eq!(model_from_1284("lixo"), None);
    }

    #[test]
    fn missing_port_is_absent_and_virtual_port_is_unknown() {
        assert_eq!(check_named("COM250:", &[]), Reading::Absent);
        assert!(matches!(
            check_named("PORTPROMPT:", &[]),
            Reading::Unknown(_)
        ));
        // Um dispositivo que sumiu entre a listagem e a abertura.
        let gone = Port {
            name: "COM250".into(),
            label: String::new(),
            bematech_usb: false,
            link: Link::Serial,
        };
        assert_eq!(check(&gone), Reading::Absent);
    }

    #[test]
    fn talks_to_a_network_printer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut byte = [0; 1];
            stream.read_exact(&mut byte).unwrap();
            stream.write_all(&[0x09]).unwrap();
            let mut command = [0; 3];
            stream.read_exact(&mut command).unwrap();
            assert_eq!(command, [0x1D, 0xF8, 0x31]);
            stream.write_all(&[0x90, 0x83, 0x90, 0x91, 0x10]).unwrap();
        });
        let port = Port {
            name: "IP".into(),
            label: "rede".into(),
            bematech_usb: false,
            link: Link::Network { address },
        };
        assert_eq!(
            check(&port),
            Reading::Bematech {
                model: "rede".into(),
                warnings: vec!["papel acabando".into()]
            }
        );
    }

    #[test]
    fn checks_ports_at_the_same_time_and_in_order() {
        // Aceitam a conexão e nunca respondem: cada verificação gasta os dois prazos de 600 ms.
        let listeners: Vec<_> = (0..4)
            .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
            .collect();
        let ports: Vec<Port> = listeners
            .iter()
            .enumerate()
            .map(|(index, listener)| Port {
                name: format!("IP{index}"),
                label: String::new(),
                bematech_usb: false,
                link: Link::Network {
                    address: listener.local_addr().unwrap().to_string(),
                },
            })
            .collect();

        let start = Instant::now();
        let mut checked = Vec::new();
        check_all(&ports.iter().collect::<Vec<_>>(), |port, reading| {
            checked.push((port.name.as_str(), reading));
        });

        let expected = ["IP0", "IP1", "IP2", "IP3"].map(|name| (name, Reading::Silent));
        assert_eq!(checked, expected);
        // Uma após a outra levariam 4,8 s.
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn discovers_real_ports() {
        for port in discover().expect("listar portas") {
            println!("{port:?}");
        }
    }
}

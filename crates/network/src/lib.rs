//! Сеть программы: сокеты UDP, соединения TCP (`tcp`) и поиск адреса по имени
//! (`standard.network` во Flick).
//!
//! Сокет открывается на порту и сразу работает с IPv4 и IPv6: внутри — сокет IPv6 и, если
//! система держит семейства раздельно (Windows), сокет IPv4 на том же порту. Адрес всегда
//! хранится как IPv6 (адрес IPv4 — `::ffff:a.b.c.d`), поэтому у программы один вид адреса.
//!
//! Отправка и приём не ждут: `receive` отвечает «ничего нет», если пакетов нет, — игра
//! спрашивает каждый кадр. Сокеты общие для всех потоков программы (задачи `parallel`
//! могут отправлять и принимать одним сокетом); номер сокета несёт поколение, поэтому
//! закрытый сокет не спутать с новым на том же месте.

mod tcp;

pub use tcp::{
    requests as tcp_requests, tcp_accept, tcp_call, tcp_close, tcp_connect, tcp_listen, tcp_peer,
    tcp_port, tcp_receive, tcp_send, tcp_state,
};

use std::cell::RefCell;
use std::io::ErrorKind;
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, ToSocketAddrs, UdpSocket,
};
use std::sync::Mutex;

thread_local! {
    /// Отправитель пакета, принятого последним в этом потоке.
    static LAST_SENDER: RefCell<Address> = const { RefCell::new(Address { octets: [0; 16], port: 0 }) };
    /// Адреса, найденные последним `resolve` в этом потоке.
    static RESOLVED: RefCell<Vec<Address>> = const { RefCell::new(Vec::new()) };
}

/// Почему сеть отказала (`NetworkError` во Flick, варианты — в этом порядке).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkError {
    /// Сети нет (система не даёт сокетов).
    Unavailable,
    /// Порт занят другой программой.
    PortInUse,
    /// Сокет закрыт (или такого нет).
    NotOpen,
    /// Пакет больше, чем можно отправить, или больше места для приёма.
    TooLarge,
    /// До адреса нет пути (нет сети этого семейства, адрес недостижим).
    Unreachable,
    /// Имя не нашлось.
    NotFound,
    /// Система отказала по другой причине.
    Failed,
    /// Никто не слушает этот порт (соединение TCP отклонено).
    Refused,
    /// Соединение TCP закрыто другой стороной или оборвалось.
    Closed,
}

impl NetworkError {
    /// Номер варианта (как во Flick).
    pub fn number(self) -> i64 {
        match self {
            NetworkError::Unavailable => 0,
            NetworkError::PortInUse => 1,
            NetworkError::NotOpen => 2,
            NetworkError::TooLarge => 3,
            NetworkError::Unreachable => 4,
            NetworkError::NotFound => 5,
            NetworkError::Failed => 6,
            NetworkError::Refused => 7,
            NetworkError::Closed => 8,
        }
    }
}

/// Адрес: 16 байтов IPv6 (IPv4 — `::ffff:a.b.c.d`) и порт.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Address {
    pub octets: [u8; 16],
    pub port: u16,
}

impl Address {
    /// Адрес из двух половин (старшая — первые 8 байтов) и порта.
    pub fn from_halves(high: u64, low: u64, port: u16) -> Address {
        let mut octets = [0; 16];
        octets[..8].copy_from_slice(&high.to_be_bytes());
        octets[8..].copy_from_slice(&low.to_be_bytes());
        Address { octets, port }
    }

    /// Половины адреса: старшая и младшая.
    pub fn halves(self) -> (u64, u64) {
        let mut high = [0; 8];
        let mut low = [0; 8];
        high.copy_from_slice(&self.octets[..8]);
        low.copy_from_slice(&self.octets[8..]);
        (u64::from_be_bytes(high), u64::from_be_bytes(low))
    }

    /// Часть адреса для Flick: 0 — старшая половина, 1 — младшая, 2 — порт; другое — 0.
    pub fn part(self, part: u64) -> u64 {
        let (high, low) = self.halves();
        match part {
            0 => high,
            1 => low,
            2 => u64::from(self.port),
            _ => 0,
        }
    }

    pub(crate) fn of(address: SocketAddr) -> Address {
        let octets = match address.ip() {
            IpAddr::V4(ip) => ip.to_ipv6_mapped().octets(),
            IpAddr::V6(ip) => ip.octets(),
        };
        Address {
            octets,
            port: address.port(),
        }
    }

    /// IPv4, если адрес — `::ffff:a.b.c.d`.
    pub(crate) fn version4(self) -> Option<Ipv4Addr> {
        Ipv6Addr::from(self.octets).to_ipv4_mapped()
    }
}

/// Открытый сокет: IPv6 (если система его даёт) и IPv4, если IPv6 не принимает IPv4 сам.
struct Socket {
    version6: Option<UdpSocket>,
    version4: Option<UdpSocket>,
    port: u16,
}

/// Место в таблице сокетов: поколение растёт при каждом закрытии.
struct Place {
    generation: u32,
    socket: Option<Socket>,
}

static SOCKETS: Mutex<Vec<Place>> = Mutex::new(Vec::new());

fn sockets() -> std::sync::MutexGuard<'static, Vec<Place>> {
    SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Номер сокета: поколение в старших 32 битах, место — в младших.
fn handle_of(place: usize, generation: u32) -> u64 {
    (u64::from(generation) << 32) | place as u64
}

fn with_socket<T>(
    handle: u64,
    work: impl FnOnce(&Socket) -> Result<T, NetworkError>,
) -> Result<T, NetworkError> {
    let table = sockets();
    let place = (handle & 0xFFFF_FFFF) as usize;
    let generation = (handle >> 32) as u32;
    match table.get(place) {
        Some(Place {
            generation: current,
            socket: Some(socket),
        }) if *current == generation => work(socket),
        _ => Err(NetworkError::NotOpen),
    }
}

pub(crate) fn error_of(error: &std::io::Error) -> NetworkError {
    match error.kind() {
        ErrorKind::AddrInUse => NetworkError::PortInUse,
        ErrorKind::AddrNotAvailable
        | ErrorKind::NetworkUnreachable
        | ErrorKind::HostUnreachable
        | ErrorKind::NetworkDown => NetworkError::Unreachable,
        ErrorKind::PermissionDenied => NetworkError::Unreachable,
        ErrorKind::Unsupported => NetworkError::Unavailable,
        _ if error.raw_os_error() == Some(MESSAGE_TOO_LARGE) => NetworkError::TooLarge,
        _ => NetworkError::Failed,
    }
}

/// «Пакет больше места» (`EMSGSIZE` / `WSAEMSGSIZE`).
#[cfg(windows)]
const MESSAGE_TOO_LARGE: i32 = 10040;
#[cfg(not(windows))]
const MESSAGE_TOO_LARGE: i32 = 90;

/// Открывает сокет UDP на порту `port` (0 — любой свободный). Ответ — номер сокета.
pub fn udp_open(port: u16) -> Result<u64, NetworkError> {
    let socket = open_both(port)?;
    let mut table = sockets();
    let place = match table.iter().position(|place| place.socket.is_none()) {
        Some(place) => place,
        None => {
            table.push(Place {
                generation: 0,
                socket: None,
            });
            table.len() - 1
        }
    };
    table[place].socket = Some(socket);
    Ok(handle_of(place, table[place].generation))
}

fn open_both(port: u16) -> Result<Socket, NetworkError> {
    // Свободный порт выбирает система для IPv6; IPv4 на том же номере может быть занят —
    // тогда новый номер (несколько попыток).
    for _ in 0..8 {
        let version6 = UdpSocket::bind(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, port, 0, 0));
        let version6 = match version6 {
            Ok(socket) => socket,
            Err(error) if error.kind() == ErrorKind::AddrInUse => {
                return Err(NetworkError::PortInUse);
            }
            // IPv6 нет вовсе — только IPv4.
            Err(_) => {
                let version4 = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port))
                    .map_err(|error| error_of(&error))?;
                let bound = version4
                    .local_addr()
                    .map_err(|error| error_of(&error))?
                    .port();
                version4
                    .set_nonblocking(true)
                    .map_err(|error| error_of(&error))?;
                return Ok(Socket {
                    version6: None,
                    version4: Some(version4),
                    port: bound,
                });
            }
        };
        let bound = version6
            .local_addr()
            .map_err(|error| error_of(&error))?
            .port();
        version6
            .set_nonblocking(true)
            .map_err(|error| error_of(&error))?;
        // Система, где IPv6 принимает и IPv4 (Linux), не даст тот же порт второй раз — так и
        // надо: хватает одного сокета. Где семейства раздельны (Windows), нужен второй.
        let version4 = match UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, bound)) {
            Ok(socket) => {
                socket
                    .set_nonblocking(true)
                    .map_err(|error| error_of(&error))?;
                Some(socket)
            }
            Err(error) if error.kind() == ErrorKind::AddrInUse => {
                if accepts_version4(&version6) {
                    None
                } else if port != 0 {
                    return Err(NetworkError::PortInUse);
                } else {
                    continue;
                }
            }
            Err(_) => None,
        };
        return Ok(Socket {
            version6: Some(version6),
            version4,
            port: bound,
        });
    }
    Err(NetworkError::PortInUse)
}

/// Принимает ли сокет IPv6 пакеты IPv4: отправка самому себе на `::ffff:127.0.0.1`.
fn accepts_version4(socket: &UdpSocket) -> bool {
    let Ok(local) = socket.local_addr() else {
        return false;
    };
    let target = SocketAddr::new(
        IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()),
        local.port(),
    );
    socket.send_to(&[], target).is_ok()
        && (0..100).any(|_| {
            let mut empty = [0u8; 1];
            match socket.recv_from(&mut empty) {
                Ok((_, from)) => from.ip().to_canonical().is_loopback(),
                Err(_) => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    false
                }
            }
        })
}

/// Порт сокета (тот, что выбрала система, если просили 0).
pub fn udp_port(handle: u64) -> Result<u16, NetworkError> {
    with_socket(handle, |socket| Ok(socket.port))
}

/// Отправляет пакет `bytes` на адрес `to`. Ответ — сколько байтов ушло (весь пакет).
pub fn udp_send(handle: u64, to: Address, bytes: &[u8]) -> Result<usize, NetworkError> {
    with_socket(handle, |socket| {
        let result = match (to.version4(), &socket.version4, &socket.version6) {
            (Some(ip), Some(version4), _) => {
                version4.send_to(bytes, SocketAddr::V4(SocketAddrV4::new(ip, to.port)))
            }
            (_, _, Some(version6)) => version6.send_to(
                bytes,
                SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::from(to.octets), to.port, 0, 0)),
            ),
            _ => return Err(NetworkError::Unreachable),
        };
        match result {
            Ok(sent) => Ok(sent),
            // Очередь отправки полна — пакет потерян, как теряется пакет в сети.
            Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(0),
            Err(error) => Err(error_of(&error)),
        }
    })
}

/// Принимает один пакет в `buffer`, не ожидая. `None` — пакетов нет. Пакет длиннее
/// `buffer` — `TooLarge` (он потерян).
pub fn udp_receive(
    handle: u64,
    buffer: &mut [u8],
) -> Result<Option<(usize, Address)>, NetworkError> {
    with_socket(handle, |socket| {
        for part in [&socket.version4, &socket.version6].into_iter().flatten() {
            // Сообщения «порт закрыт» о прошлых отправках (Windows) — не пакеты: дальше.
            for _ in 0..64 {
                match part.recv_from(buffer) {
                    Ok((count, from)) => {
                        let from = Address::of(from);
                        LAST_SENDER.with(|last| *last.borrow_mut() = from);
                        return Ok(Some((count, from)));
                    }
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == ErrorKind::ConnectionReset => continue,
                    Err(error) => return Err(error_of(&error)),
                }
            }
        }
        Ok(None)
    })
}

/// Отправитель пакета, принятого последним в этом потоке (`udp_receive`).
pub fn last_sender() -> Address {
    LAST_SENDER.with(|last| *last.borrow())
}

/// Адрес номер `number`, найденный последним `resolve_and_keep` в этом потоке.
pub fn resolved(number: usize) -> Option<Address> {
    RESOLVED.with(|list| list.borrow().get(number).copied())
}

/// `resolve`, запомнив найденное для `resolved`; ответ — сколько адресов.
pub fn resolve_and_keep(name: &str) -> Result<usize, NetworkError> {
    let found = resolve(name);
    RESOLVED.with(|list| {
        let mut list = list.borrow_mut();
        list.clear();
        if let Ok(found) = &found {
            list.extend(found.iter().copied());
        }
    });
    found.map(|found| found.len())
}

/// Закрывает сокет; закрытый или чужой номер — ничего.
pub fn udp_close(handle: u64) {
    let mut table = sockets();
    let place = (handle & 0xFFFF_FFFF) as usize;
    let generation = (handle >> 32) as u32;
    if let Some(entry) = table.get_mut(place)
        && entry.generation == generation
        && entry.socket.is_some()
    {
        entry.socket = None;
        entry.generation = entry.generation.wrapping_add(1);
    }
}

/// Адреса по имени (`example.com`, `localhost`, `192.168.0.10`, `::1`) — ждёт ответа
/// системы (DNS). Сначала IPv4, потом IPv6, без повторов; порт — 0.
pub fn resolve(name: &str) -> Result<Vec<Address>, NetworkError> {
    if name.is_empty() || name.contains('\0') {
        return Err(NetworkError::NotFound);
    }
    let found = (name, 0)
        .to_socket_addrs()
        .map_err(|_| NetworkError::NotFound)?;
    let mut version4 = Vec::new();
    let mut version6 = Vec::new();
    for address in found {
        let address = Address::of(address);
        let list = if address.version4().is_some() {
            &mut version4
        } else {
            &mut version6
        };
        if !list.contains(&address) {
            list.push(address);
        }
    }
    version4.extend(version6);
    if version4.is_empty() {
        return Err(NetworkError::NotFound);
    }
    Ok(version4)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn localhost(port: u16) -> Address {
        Address::of(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port))
    }

    fn receive_soon(handle: u64, buffer: &mut [u8]) -> Option<(usize, Address)> {
        for _ in 0..200 {
            if let Some(found) = udp_receive(handle, buffer).expect("receive") {
                return Some(found);
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        None
    }

    #[test]
    fn packets_go_between_two_sockets() {
        let server = udp_open(0).expect("server");
        let client = udp_open(0).expect("client");
        let server_port = udp_port(server).expect("port");
        assert_ne!(server_port, 0);
        let mut buffer = [0u8; 64];
        assert_eq!(udp_receive(server, &mut buffer), Ok(None));
        assert_eq!(udp_send(client, localhost(server_port), b"hello"), Ok(5));
        let (count, from) = receive_soon(server, &mut buffer).expect("a packet");
        assert_eq!(&buffer[..count], b"hello");
        assert_eq!(from, localhost(udp_port(client).expect("port")));
        assert_eq!(last_sender(), from);
        // Ответ — на адрес отправителя.
        assert_eq!(udp_send(server, from, b"hi"), Ok(2));
        let (count, _) = receive_soon(client, &mut buffer).expect("an answer");
        assert_eq!(&buffer[..count], b"hi");
        udp_close(server);
        udp_close(client);
    }

    #[test]
    fn closed_sockets_are_not_mixed_up_with_new_ones() {
        let first = udp_open(0).expect("open");
        udp_close(first);
        assert_eq!(udp_port(first), Err(NetworkError::NotOpen));
        let second = udp_open(0).expect("open");
        assert_ne!(first, second);
        assert_eq!(udp_port(first), Err(NetworkError::NotOpen));
        assert_eq!(
            udp_send(first, localhost(1), b"x"),
            Err(NetworkError::NotOpen)
        );
        udp_close(first);
        assert!(udp_port(second).is_ok());
        udp_close(second);
    }

    #[test]
    fn a_taken_port_is_reported() {
        let first = udp_open(0).expect("open");
        let port = udp_port(first).expect("port");
        assert_eq!(udp_open(port), Err(NetworkError::PortInUse));
        udp_close(first);
    }

    #[test]
    fn a_long_packet_does_not_fit_a_short_buffer() {
        let server = udp_open(0).expect("server");
        let client = udp_open(0).expect("client");
        let port = udp_port(server).expect("port");
        udp_send(client, localhost(port), &[7; 100]).expect("send");
        let mut small = [0u8; 10];
        let mut result = Ok(None);
        for _ in 0..200 {
            result = udp_receive(server, &mut small);
            if result != Ok(None) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        // Linux отдаёт начало пакета, Windows — ошибку; оба — пакет не целиком.
        assert!(matches!(
            result,
            Ok(Some((10, _))) | Err(NetworkError::TooLarge)
        ));
        udp_close(server);
        udp_close(client);
    }

    #[test]
    fn names_and_numbers_are_resolved() {
        let found = resolve("127.0.0.1").expect("a number");
        assert_eq!(found, vec![localhost(0)]);
        let local = resolve("localhost").expect("localhost");
        assert!(!local.is_empty());
        assert_eq!(resolve(""), Err(NetworkError::NotFound));
        assert_eq!(resolve_and_keep("127.0.0.1"), Ok(1));
        assert_eq!(resolved(0), Some(localhost(0)));
        assert_eq!(resolved(1), None);
        assert_eq!(
            resolve_and_keep("no such name.invalid"),
            Err(NetworkError::NotFound)
        );
        assert_eq!(resolved(0), None);
        let (high, low) = localhost(5).halves();
        assert_eq!(Address::from_halves(high, low, 5), localhost(5));
        assert_eq!(high, 0);
        assert_eq!(low, 0x0000_FFFF_7F00_0001);
    }
}

//! TCP: надёжный поток байтов между двумя программами (`TcpListener`, `TcpConnection` во
//! Flick). Для чата, входа в игру, загрузки файлов — там, где байты должны дойти все и по
//! порядку; движение в игре — по UDP.
//!
//! Ничто не ждёт: соединение устанавливается в фоне (`tcp_state` говорит, готово ли),
//! отправка берёт столько, сколько влезло в очередь системы (остальное отправляют в следующем
//! кадре), приём отвечает «ничего нет». Слушатель, как сокет UDP, принимает и IPv4, и IPv6.
//! Задержка Нейгла выключена: маленькие сообщения уходят сразу.

use std::io::{ErrorKind, Read, Write};
use std::net::{
    Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, TcpListener, TcpStream,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::{Address, NetworkError, error_of};

/// Сколько ждать ответа другой стороны при соединении.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Сокет TCP в таблице.
enum Tcp {
    /// Слушатель: IPv6 (если система его даёт) и IPv4, если IPv6 не принимает IPv4 сам.
    Listener {
        version6: Option<TcpListener>,
        version4: Option<TcpListener>,
        port: u16,
    },
    /// Соединение устанавливается в фоне: ответ положит поток соединения.
    Connecting {
        outcome: Arc<Mutex<Option<Result<TcpStream, NetworkError>>>>,
        peer: Address,
    },
    Connected {
        stream: TcpStream,
        peer: Address,
    },
    /// Соединение не удалось или оборвалось: ответ на всё, кроме закрытия.
    Failed {
        error: NetworkError,
        peer: Address,
    },
}

/// Место в таблице: поколение растёт при каждом закрытии.
struct Place {
    generation: u32,
    socket: Option<Tcp>,
}

static SOCKETS: Mutex<Vec<Place>> = Mutex::new(Vec::new());

fn sockets() -> std::sync::MutexGuard<'static, Vec<Place>> {
    SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn insert(socket: Tcp) -> u64 {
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
    (u64::from(table[place].generation) << 32) | place as u64
}

fn with_socket<T>(
    handle: u64,
    work: impl FnOnce(&mut Tcp) -> Result<T, NetworkError>,
) -> Result<T, NetworkError> {
    let mut table = sockets();
    let place = (handle & 0xFFFF_FFFF) as usize;
    let generation = (handle >> 32) as u32;
    match table.get_mut(place) {
        Some(Place {
            generation: current,
            socket: Some(socket),
        }) if *current == generation => {
            // Соединение, которое устанавливалось в фоне, — готово ли.
            if let Tcp::Connecting { outcome, peer } = socket {
                let peer = *peer;
                let finished = outcome
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                match finished {
                    Some(Ok(stream)) => *socket = Tcp::Connected { stream, peer },
                    Some(Err(error)) => *socket = Tcp::Failed { error, peer },
                    None => {}
                }
            }
            work(socket)
        }
        _ => Err(NetworkError::NotOpen),
    }
}

/// Ошибка соединения: другая сторона закрыла его или никто не слушает порт.
fn stream_error(error: &std::io::Error) -> NetworkError {
    match error.kind() {
        ErrorKind::ConnectionRefused => NetworkError::Refused,
        ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::BrokenPipe
        | ErrorKind::UnexpectedEof
        | ErrorKind::NotConnected => NetworkError::Closed,
        ErrorKind::TimedOut => NetworkError::Unreachable,
        _ => error_of(error),
    }
}

/// Соединение готово к работе: без ожидания и без задержки Нейгла.
fn prepare(stream: &TcpStream) -> Result<(), NetworkError> {
    stream
        .set_nonblocking(true)
        .map_err(|error| error_of(&error))?;
    stream.set_nodelay(true).map_err(|error| error_of(&error))
}

/// Слушает порт `port` (0 — любой свободный). Ответ — номер слушателя.
pub fn tcp_listen(port: u16) -> Result<u64, NetworkError> {
    // Свободный порт выбирает система для IPv6; IPv4 на том же номере может быть занят —
    // тогда новый номер (несколько попыток).
    for _ in 0..8 {
        let version6 = match TcpListener::bind(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, port, 0, 0))
        {
            Ok(listener) => listener,
            Err(error) if error.kind() == ErrorKind::AddrInUse => {
                return Err(NetworkError::PortInUse);
            }
            // IPv6 нет вовсе — только IPv4.
            Err(_) => {
                let version4 = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port))
                    .map_err(|error| error_of(&error))?;
                version4
                    .set_nonblocking(true)
                    .map_err(|error| error_of(&error))?;
                let bound = version4
                    .local_addr()
                    .map_err(|error| error_of(&error))?
                    .port();
                return Ok(insert(Tcp::Listener {
                    version6: None,
                    version4: Some(version4),
                    port: bound,
                }));
            }
        };
        version6
            .set_nonblocking(true)
            .map_err(|error| error_of(&error))?;
        let bound = version6
            .local_addr()
            .map_err(|error| error_of(&error))?
            .port();
        // Где IPv6 принимает и IPv4 (Linux), второй слушатель на том же порту не нужен (и
        // система его не даст); где семейства раздельны (Windows), он нужен.
        let version4 = match TcpListener::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, bound)) {
            Ok(listener) => {
                listener
                    .set_nonblocking(true)
                    .map_err(|error| error_of(&error))?;
                Some(listener)
            }
            Err(error) if error.kind() == ErrorKind::AddrInUse => {
                if cfg!(windows) {
                    if port != 0 {
                        return Err(NetworkError::PortInUse);
                    }
                    continue;
                }
                None
            }
            Err(_) => None,
        };
        return Ok(insert(Tcp::Listener {
            version6: Some(version6),
            version4,
            port: bound,
        }));
    }
    Err(NetworkError::PortInUse)
}

/// Принимает пришедшее соединение, не ожидая. `None` — никто не пришёл.
pub fn tcp_accept(listener: u64) -> Result<Option<u64>, NetworkError> {
    let accepted = with_socket(listener, |socket| {
        let Tcp::Listener {
            version6, version4, ..
        } = socket
        else {
            return Err(NetworkError::NotOpen);
        };
        for part in [&*version4, &*version6].into_iter().flatten() {
            match part.accept() {
                Ok((stream, from)) => return Ok(Some((stream, Address::of(from)))),
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                // Ушедший до приёма — не соединение: дальше.
                Err(error) if stream_error(&error) == NetworkError::Closed => {}
                Err(error) => return Err(error_of(&error)),
            }
        }
        Ok(None)
    })?;
    let Some((stream, peer)) = accepted else {
        return Ok(None);
    };
    prepare(&stream)?;
    Ok(Some(insert(Tcp::Connected { stream, peer })))
}

/// Начинает соединение с `to`; оно устанавливается в фоне (`tcp_state`). Ответ — номер
/// соединения.
pub fn tcp_connect(to: Address) -> Result<u64, NetworkError> {
    let target = match to.version4() {
        Some(ip) => SocketAddr::V4(SocketAddrV4::new(ip, to.port)),
        None => SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::from(to.octets), to.port, 0, 0)),
    };
    if to.port == 0 {
        return Err(NetworkError::Unreachable);
    }
    let outcome = Arc::new(Mutex::new(None));
    let answer = Arc::clone(&outcome);
    std::thread::Builder::new()
        .name("flick tcp connect".to_string())
        .spawn(move || {
            let result = TcpStream::connect_timeout(&target, CONNECT_TIMEOUT)
                .map_err(|error| stream_error(&error))
                .and_then(|stream| prepare(&stream).map(|()| stream));
            *answer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(result);
        })
        .map_err(|_| NetworkError::Unavailable)?;
    Ok(insert(Tcp::Connecting { outcome, peer: to }))
}

/// Готово ли соединение: `false` — ещё устанавливается; ошибка — не удалось или оборвалось.
/// Слушатель всегда готов.
pub fn tcp_state(handle: u64) -> Result<bool, NetworkError> {
    with_socket(handle, |socket| match socket {
        Tcp::Listener { .. } | Tcp::Connected { .. } => Ok(true),
        Tcp::Connecting { .. } => Ok(false),
        Tcp::Failed { error, .. } => Err(*error),
    })
}

/// Отправляет начало `bytes`, не ожидая: ответ — сколько байтов взяла очередь системы
/// (0 — очередь полна или соединение ещё устанавливается; остальное отправляют позже).
pub fn tcp_send(handle: u64, bytes: &[u8]) -> Result<usize, NetworkError> {
    with_socket(handle, |socket| match socket {
        Tcp::Connecting { .. } => Ok(0),
        Tcp::Failed { error, .. } => Err(*error),
        Tcp::Listener { .. } => Err(NetworkError::NotOpen),
        Tcp::Connected { stream, peer } => {
            if bytes.is_empty() {
                return Ok(0);
            }
            match stream.write(bytes) {
                Ok(sent) => Ok(sent),
                Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(0),
                Err(error) if error.kind() == ErrorKind::Interrupted => Ok(0),
                Err(error) => {
                    let error = stream_error(&error);
                    *socket = Tcp::Failed { error, peer: *peer };
                    Err(error)
                }
            }
        }
    })
}

/// Принимает пришедшие байты в начало `buffer`, не ожидая. `None` — пока ничего нет;
/// `Closed` — другая сторона закрыла соединение и всё отправленное ею уже принято.
pub fn tcp_receive(handle: u64, buffer: &mut [u8]) -> Result<Option<usize>, NetworkError> {
    with_socket(handle, |socket| match socket {
        Tcp::Connecting { .. } => Ok(None),
        Tcp::Failed { error, .. } => Err(*error),
        Tcp::Listener { .. } => Err(NetworkError::NotOpen),
        Tcp::Connected { stream, peer } => {
            if buffer.is_empty() {
                return Ok(Some(0));
            }
            match stream.read(buffer) {
                Ok(0) => {
                    *socket = Tcp::Failed {
                        error: NetworkError::Closed,
                        peer: *peer,
                    };
                    Err(NetworkError::Closed)
                }
                Ok(count) => Ok(Some(count)),
                Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(None),
                Err(error) if error.kind() == ErrorKind::Interrupted => Ok(None),
                Err(error) => {
                    let error = stream_error(&error);
                    *socket = Tcp::Failed { error, peer: *peer };
                    Err(error)
                }
            }
        }
    })
}

/// Порт: слушателя (тот, что выбрала система, если просили 0) или своей стороны соединения
/// (0, пока оно устанавливается).
pub fn tcp_port(handle: u64) -> Result<u16, NetworkError> {
    with_socket(handle, |socket| match socket {
        Tcp::Listener { port, .. } => Ok(*port),
        Tcp::Connected { stream, .. } => stream
            .local_addr()
            .map(|address| address.port())
            .map_err(|error| error_of(&error)),
        Tcp::Connecting { .. } | Tcp::Failed { .. } => Ok(0),
    })
}

/// Адрес другой стороны соединения (у слушателя — нули).
pub fn tcp_peer(handle: u64) -> Result<Address, NetworkError> {
    with_socket(handle, |socket| match socket {
        Tcp::Listener { .. } => Ok(Address {
            octets: [0; 16],
            port: 0,
        }),
        Tcp::Connecting { peer, .. } | Tcp::Connected { peer, .. } | Tcp::Failed { peer, .. } => {
            Ok(*peer)
        }
    })
}

/// Закрывает слушателя или соединение (отправленное уходит до конца); закрытый или чужой
/// номер — ничего.
pub fn tcp_close(handle: u64) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn localhost(port: u16) -> Address {
        Address::of(SocketAddr::new(
            std::net::IpAddr::V4(Ipv4Addr::LOCALHOST),
            port,
        ))
    }

    fn soon<T>(mut attempt: impl FnMut() -> Option<T>) -> T {
        for _ in 0..1000 {
            if let Some(found) = attempt() {
                return found;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("nothing came in two seconds");
    }

    #[test]
    fn bytes_go_both_ways_in_order() {
        let listener = tcp_listen(0).expect("listen");
        let port = tcp_port(listener).expect("port");
        assert_ne!(port, 0);
        assert_eq!(tcp_accept(listener), Ok(None));
        let client = tcp_connect(localhost(port)).expect("connect");
        soon(|| tcp_state(client).expect("state").then_some(()));
        let server = soon(|| tcp_accept(listener).expect("accept"));
        assert_eq!(tcp_peer(client), Ok(localhost(port)));
        assert_eq!(tcp_peer(server).map(|peer| peer.port), tcp_port(client));
        let mut buffer = [0u8; 64];
        assert_eq!(tcp_receive(server, &mut buffer), Ok(None));
        let message: Vec<u8> = (0..200u8).collect();
        let mut sent = 0;
        while sent < message.len() {
            sent += tcp_send(client, &message[sent..]).expect("send");
        }
        let mut received = Vec::new();
        while received.len() < message.len() {
            let count = soon(|| tcp_receive(server, &mut buffer).expect("receive"));
            received.extend_from_slice(&buffer[..count]);
        }
        assert_eq!(received, message);
        assert_eq!(tcp_send(server, b"ok"), Ok(2));
        let count = soon(|| tcp_receive(client, &mut buffer).expect("answer"));
        assert_eq!(&buffer[..count], b"ok");
        // Закрытие другой стороной — `Closed` после всего отправленного.
        tcp_close(client);
        let closed = soon(|| match tcp_receive(server, &mut buffer) {
            Ok(None) => None,
            other => Some(other),
        });
        assert_eq!(closed, Err(NetworkError::Closed));
        assert_eq!(tcp_send(server, b"x"), Err(NetworkError::Closed));
        tcp_close(server);
        tcp_close(listener);
        assert_eq!(tcp_port(listener), Err(NetworkError::NotOpen));
    }

    #[test]
    fn nobody_listening_is_refused() {
        // Порт, который только что был свободен: слушатель закрыт.
        let listener = tcp_listen(0).expect("listen");
        let port = tcp_port(listener).expect("port");
        tcp_close(listener);
        let client = tcp_connect(localhost(port)).expect("connect");
        let state = soon(|| match tcp_state(client) {
            Ok(false) => None,
            other => Some(other),
        });
        assert_eq!(state, Err(NetworkError::Refused));
        tcp_close(client);
    }

    #[test]
    fn a_taken_port_is_reported() {
        let first = tcp_listen(0).expect("listen");
        let port = tcp_port(first).expect("port");
        assert_eq!(tcp_listen(port), Err(NetworkError::PortInUse));
        tcp_close(first);
    }
}

/// Номера просьб TCP для одной функции среды выполнения (`tcp_call`); порядок — как у
/// `NetworkRequest::Tcp…` в IR.
pub mod requests {
    pub const LISTEN: u32 = 0;
    pub const ACCEPT: u32 = 1;
    pub const CONNECT: u32 = 2;
    pub const STATE: u32 = 3;
    pub const SEND: u32 = 4;
    pub const RECEIVE: u32 = 5;
    pub const PORT: u32 = 6;
    pub const PEER: u32 = 7;
    pub const CLOSE: u32 = 8;
}

/// Одна просьба TCP с ответом-числом, как у `Network` во Flick: не меньше 0 — успех; −1 —
/// пока ничего (`ACCEPT`, `RECEIVE`); −2 − n — ошибка n (`NetworkError`). `values` —
/// порт (`LISTEN`), половины адреса и порт (`CONNECT`), часть адреса (`PEER`: 0, 1 — половины,
/// 2 — порт; ответ — её биты); `bytes` — что отправить (`SEND`) или куда принять
/// (`RECEIVE`). `STATE`: 0 — устанавливается, 1 — готово.
pub fn tcp_call(request: u32, handle: u64, values: [u64; 3], bytes: &mut [u8]) -> i64 {
    let failure = |error: NetworkError| -2 - error.number();
    let answer = match request {
        requests::LISTEN => {
            tcp_listen(u16::try_from(values[0]).unwrap_or(u16::MAX)).map(|handle| handle as i64)
        }
        requests::ACCEPT => {
            tcp_accept(handle).map(|accepted| accepted.map_or(-1, |handle| handle as i64))
        }
        requests::CONNECT => tcp_connect(Address::from_halves(
            values[0],
            values[1],
            u16::try_from(values[2]).unwrap_or(0),
        ))
        .map(|handle| handle as i64),
        requests::STATE => tcp_state(handle).map(i64::from),
        requests::SEND => tcp_send(handle, bytes).map(|sent| sent as i64),
        requests::RECEIVE => {
            tcp_receive(handle, bytes).map(|count| count.map_or(-1, |count| count as i64))
        }
        requests::PORT => tcp_port(handle).map(i64::from),
        requests::PEER => tcp_peer(handle).map(|peer| peer.part(values[0]) as i64),
        requests::CLOSE => {
            tcp_close(handle);
            Ok(0)
        }
        _ => Err(NetworkError::Failed),
    };
    answer.unwrap_or_else(failure)
}

use std::future::Future;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crabby_config::credentials::NntpLogin;
use crabby_egress::{NewsStream, news_server};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::Error;
use crate::nntp::{Article, Connection};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const STAT_BATCH: usize = 100;
const ATTEMPTS: usize = 2;
const MAX_IDLE: Duration = Duration::from_secs(45);

pub trait Connect: Send + Sync + 'static {
    type Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    fn connect(&self) -> impl Future<Output = io::Result<Self::Stream>> + Send;
}

pub struct NewsServer;

impl Connect for NewsServer {
    type Stream = NewsStream;

    fn connect(&self) -> impl Future<Output = io::Result<NewsStream>> + Send {
        news_server()
    }
}

#[derive(Clone, Copy)]
enum Command<'a> {
    Body(&'a str),
    Stat(&'a [&'a str]),
}

enum Answer {
    Body(Article),
    Stat(Vec<bool>),
}

impl Answer {
    fn complete(&self, command: Command<'_>) -> bool {
        match (self, command) {
            (Self::Stat(present), Command::Stat(ids)) => present.len() == ids.len(),
            _ => true,
        }
    }
}

pub struct Pool<C: Connect> {
    connector: C,
    login: Option<NntpLogin>,
    permits: Semaphore,
    size: usize,
    idle: Mutex<Vec<(Connection<C::Stream>, Instant)>>,
}

impl<C: Connect> Pool<C> {
    pub fn new(connector: C, login: Option<NntpLogin>, size: usize) -> Self {
        let size = size.max(1);
        Self {
            connector,
            login,
            permits: Semaphore::new(size),
            size,
            idle: Mutex::new(Vec::with_capacity(size)),
        }
    }

    pub fn size(&self) -> usize {
        self.size
    }

    fn take_idle(&self) -> Option<Connection<C::Stream>> {
        let mut idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
        idle.retain(|(_, since)| since.elapsed() < MAX_IDLE);
        idle.pop().map(|(connection, _)| connection)
    }

    fn give_back(&self, connection: Connection<C::Stream>) {
        self.idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((connection, Instant::now()));
    }

    fn drop_idle(&self) {
        self.idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    async fn open(&self) -> Result<Connection<C::Stream>, Error> {
        let opened = async {
            let stream = self.connector.connect().await?;
            Connection::open(stream, self.login.as_ref()).await
        };
        timeout(COMMAND_TIMEOUT, opened)
            .await
            .map_err(|_| Error::Timeout)?
    }

    async fn run(&self, command: Command<'_>) -> Result<Answer, Error> {
        let _permit = self.permits.acquire().await.map_err(|_| Error::Busy)?;
        let mut last = Error::Protocol;
        for _ in 0..ATTEMPTS {
            let (mut connection, reused) = match self.take_idle() {
                Some(connection) => (connection, true),
                None => (self.open().await?, false),
            };
            let answer = timeout(COMMAND_TIMEOUT, async {
                match command {
                    Command::Body(id) => connection.body(id).await.map(Answer::Body),
                    Command::Stat(ids) => connection.stat(ids).await.map(Answer::Stat),
                }
            })
            .await
            .unwrap_or(Err(Error::Timeout));
            match answer {
                Ok(answer) => {
                    if answer.complete(command) {
                        self.give_back(connection);
                    }
                    return Ok(answer);
                }
                Err(error) if error.keeps_connection() => {
                    self.give_back(connection);
                    return Err(error);
                }
                Err(error)
                    if reused && matches!(error, Error::Io(_) | Error::Busy | Error::Protocol) =>
                {
                    self.drop_idle();
                    last = error;
                }
                Err(error) => return Err(error),
            }
        }
        Err(last)
    }

    pub async fn body(&self, id: &str) -> Result<Article, Error> {
        match self.run(Command::Body(id)).await? {
            Answer::Body(article) => Ok(article),
            Answer::Stat(_) => Err(Error::Protocol),
        }
    }

    async fn stat_batch(&self, ids: &[&str]) -> Result<Vec<bool>, Error> {
        match self.run(Command::Stat(ids)).await? {
            Answer::Stat(present) => Ok(present),
            Answer::Body(_) => Err(Error::Protocol),
        }
    }

    pub async fn close(&self) {
        let connections: Vec<_> =
            std::mem::take(&mut *self.idle.lock().unwrap_or_else(PoisonError::into_inner));
        for (connection, _) in connections {
            connection.quit().await;
        }
    }
}

pub async fn stat_all<C: Connect>(pool: &Arc<Pool<C>>, ids: Vec<String>) -> Result<usize, Error> {
    let ids = Arc::new(ids);
    let mut tasks = JoinSet::new();
    let batches = ids.len().div_ceil(STAT_BATCH);
    for batch in 0..batches {
        let pool = Arc::clone(pool);
        let ids = Arc::clone(&ids);
        tasks.spawn(async move {
            let start = batch * STAT_BATCH;
            let end = (start + STAT_BATCH).min(ids.len());
            let slice: Vec<&str> = ids[start..end].iter().map(String::as_str).collect();
            pool.stat_batch(&slice).await
        });
    }
    let mut missing = 0;
    while let Some(result) = tasks.join_next().await {
        let present = result.map_err(|_| Error::Protocol)??;
        missing += present.iter().filter(|&&present| !present).count();
        if missing > 0 {
            break;
        }
    }
    Ok(missing)
}

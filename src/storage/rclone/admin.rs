//! Administrative rclone calls: capture, recursive listing, config dump and crypt checks.

use super::*;

impl RcloneContext {
    /// Runs `rclone <args>` and returns its stdout, bounded by `ADMIN_LIMIT`.
    /// When `args` contain `-- <address>`, the call takes that remote's permit,
    /// per-account flags and traffic metering. Used for `about`, `config dump`,
    /// keepalive probes and doctor bundles.
    pub(crate) fn capture(
        &self,
        ctx: &OperationContext,
        args: &[&str],
    ) -> Result<Vec<u8>, StorageError> {
        let address = args
            .iter()
            .position(|arg| *arg == "--")
            .and_then(|at| args.get(at + 1))
            .copied();
        self.capture_for(ctx, args, address)
    }

    /// Loopback RC takes JSON rather than a positional `-- <address>`. Charge
    /// its reads to the same account and enforce the same bounded capture.
    pub(super) fn capture_for(
        &self,
        ctx: &OperationContext,
        args: &[&str],
        address: Option<&str>,
    ) -> Result<Vec<u8>, StorageError> {
        let mut sink = BoundedVec {
            bytes: Vec::new(),
            limit: ADMIN_LIMIT,
        };
        let _permit = match address {
            Some(address) => permit(ctx, address)?,
            None => None,
        };
        let op = address.map(|address| self.op(address, traffic::Direction::Other));
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let mut command = match address {
            Some(address) => self.command_for(address, &args, TpsLane::Other),
            None => self.command(&args),
        };
        let listing = args.first().is_some_and(|arg| arg == "lsjson")
            && args.iter().take_while(|a| *a != "--").any(|arg| arg == "--files-only");
        let mut execute = || process::run_metered(&mut command, ctx, None, &mut sink, false, op.as_ref());
        let result = if listing { route_cost::command(false, execute) } else { execute() };
        if let Some(op) = op {
            op.finish(&result);
        }
        result?;
        Ok(sink.bytes)
    }
    /// Recursive `lsjson` of a user tree, which may be far larger than admin
    /// output. Still bounded so a runaway listing cannot exhaust memory.
    pub(crate) fn list_recursive(
        &self,
        ctx: &OperationContext,
        address: &str,
    ) -> Result<Vec<u8>, StorageError> {
        if let Some(daemon) = self.daemon_for(address) {
            let _permit = permit(ctx, address)?;
            let op = self.op(address, traffic::Direction::Other);
            match route_cost::rpc(route_cost::Rpc::List, || daemon.list(ctx, address, LIST_LIMIT)) {
                Ok(bytes) => {
                    op.received(bytes.len() as u64);
                    op.finish(&Ok::<(), StorageError>(()));
                    return Ok(bytes);
                }
                Err(daemon::Failure::Definite(error)) => {
                    let result = Err(error);
                    op.finish(&result);
                    return result;
                }
                Err(daemon::Failure::Fallback) => {}
            }
        }
        let mut sink = BoundedVec {
            bytes: Vec::new(),
            limit: LIST_LIMIT,
        };
        let args = ["lsjson", "-R", "--no-mimetype", "--", address];
        let _permit = permit(ctx, address)?;
        let op = self.op(address, traffic::Direction::Other);
        let result = process::run_metered(
            &mut self.command_for(
                address,
                &args.iter().map(OsString::from).collect::<Vec<_>>(),
                TpsLane::Other,
            ),
            ctx,
            None,
            &mut sink,
            false,
            Some(&op),
        );
        op.finish(&result);
        result?;
        Ok(sink.bytes)
    }
    /// Parsed `rclone config dump`; errors unless it is a JSON object. Contains
    /// secrets, so callers must never log or copy its values.
    pub(crate) fn config_dump(&self, ctx: &OperationContext) -> Result<Value, StorageError> {
        // Every gated upload asks (`ensure_crypt`): a cached dump spares an
        // `rclone config dump` process per shard. It is reused while the
        // config file keeps its size and modification time; without a
        // readable file the dump is always read again.
        type Cache = HashMap<String, (Option<PathBuf>, daemon::Fingerprint, Option<Value>)>;
        static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
        let key = format!("{}|{:?}", self.route_identity(), self.environment);
        let cache = CACHE.get_or_init(Default::default);
        let known_file = cache.lock().ok().and_then(|c| {
            c.get(&key)
                .map(|(file, stamp, dump)| (file.clone(), *stamp, dump.clone()))
        });
        let file = match &known_file {
            Some((file, _, _)) => file.clone(),
            None => daemon::config_file(self),
        };
        // Size alone cannot tell an edit apart: no modification time, no cache.
        let stamp = file
            .as_deref()
            .and_then(daemon::fingerprint)
            .filter(|(_, modified)| modified.is_some());
        if let Some((_, Some(cached), Some(dump))) = &known_file {
            if stamp == Some(*cached) {
                return Ok(dump.clone());
            }
        }
        let value = self.fresh_config_dump(ctx)?;
        if let Ok(mut cache) = cache.lock() {
            cache.insert(key, (file, stamp, stamp.map(|_| value.clone())));
        }
        Ok(value)
    }
    /// A trust decision must not rely on a cache indexed by size and mtime.
    pub(crate) fn fresh_config_dump(&self, ctx: &OperationContext) -> Result<Value, StorageError> {
        let bytes = zeroize::Zeroizing::new(self.capture(ctx, &["config", "dump"])?);
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|_| invalid("invalid rclone config JSON"))?;
        if !value.is_object() {
            return Err(invalid("rclone config must be an object"));
        }
        Ok(value)
    }

    /// Write gate for the rclone route: `destination` must name a configured
    /// `crypt` remote with data encryption enabled, and no policy-changing env
    /// override may be present. Called by `storage::writer` before writes.
    pub(crate) fn ensure_crypt(
        &self,
        ctx: &OperationContext,
        destination: &str,
    ) -> Result<(), StorageError> {
        process::check(ctx)?;
        let remote = remote_name(destination)?;
        self.check_policy_environment(false)?;
        let config = self.config_dump(ctx)?;
        let entry = crate::crypt::alias::crypt_entry(&config, remote)
            .map_err(|_| invalid("unresolved crypt destination or compatibility alias"))?;
        if !entry
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t.eq_ignore_ascii_case("crypt"))
        {
            return Err(invalid("refusing write to non-crypt destination"));
        }
        match entry.get("no_data_encryption") {
            None | Some(Value::Bool(false)) => Ok(()),
            Some(Value::String(text))
                if matches!(
                    text.trim().to_ascii_lowercase().as_str(),
                    "false" | "0" | "no" | "off"
                ) =>
            {
                Ok(())
            }
            Some(Value::Bool(true)) => Err(invalid("crypt data encryption disabled")),
            Some(Value::String(text))
                if matches!(
                    text.trim().to_ascii_lowercase().as_str(),
                    "true" | "1" | "yes" | "on"
                ) =>
            {
                Err(invalid("crypt data encryption disabled"))
            }
            _ => Err(invalid("invalid crypt encryption setting")),
        }
    }
    /// Do not resolve a Windows config from cwd or user defaults. A user-
    /// supplied password command, profile overrides or alternate config would
    /// make the policy observed by the application ambiguous.
    #[cfg(all(windows, feature="windows-strict-backup"))]
    pub(crate) fn windows_backup_config(&self, ctx:&OperationContext) -> anyhow::Result<(Value,blake3::Hash,PathBuf)> {
        let mut config = None;
        for (name, value) in &self.environment {
            let key = name.to_string_lossy().to_ascii_uppercase();
            match key.as_str() {
                "RCLONE_CONFIG" => anyhow::ensure!(config.replace(PathBuf::from(value)).is_none(), "ambiguous RCLONE_CONFIG"),
                "RCLONE_CONFIG_PASS" => (),
                _ if key.starts_with("RCLONE_") => anyhow::bail!("unexpected rclone override in fixed backup"),
                _ => (),
            }
        }
        anyhow::ensure!(matches!(self.config, ConfigSelection::Inherited), "ambiguous configuration source");
        let path = config.ok_or_else(|| anyhow::anyhow!("explicit protected RCLONE_CONFIG required"))?;
        let (snapshot, pin) = crate::storage::sftp_ssh::with_windows_config(&self.executable, &path, || Ok(self.fresh_config_dump(ctx)?))?;
        Ok((snapshot,pin,path))
    }

    /// The strict SFTP route must also agree with the legacy crypt reader.
    /// rclone-specific overrides may redirect that reader despite a matching dump.
    pub(crate) fn check_strict_sftp_environment(&self) -> Result<(), StorageError> {
        self.check_policy_environment(true)?;
        if self.environment.iter().any(|(key, _)| {
            key.to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("RCLONE_SFTP_")
        }) {
            return Err(invalid(
                "rclone SFTP environment overrides are not supported by fixed backup",
            ));
        }
        Ok(())
    }

    /// Freeze environment for inspection/I/O and fail closed on overrides that
    /// could make effective policy disagree with config dump. Never log values.
    /// Native crypt also refuses every `RCLONE_CRYPT_*` override, because RPool
    /// encrypts from the config dump alone.
    pub(crate) fn check_policy_environment(&self, native_crypt: bool) -> Result<(), StorageError> {
        if self.environment.iter().any(|(key, _)| {
            let key = key.to_string_lossy().to_ascii_uppercase();
            key == "RCLONE_CRYPT_NO_DATA_ENCRYPTION"
                || (native_crypt && key.starts_with("RCLONE_CRYPT_"))
                || (key.starts_with("RCLONE_CONFIG_") && key != "RCLONE_CONFIG_PASS")
        }) {
            return Err(invalid(
                "rclone policy-changing environment override is not supported",
            ));
        }
        Ok(())
    }
}
